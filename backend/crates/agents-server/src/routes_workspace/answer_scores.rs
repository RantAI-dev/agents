//! Helpful or not: the score a person gives an answer in their own chat
//! (`/v1/chats/{id}/messages/{messageId}/score`), and what an agent's editors read of it
//! (`/v1/agents/{id}/feedback`).
//!
//! The two sides never meet: the editors' side returns counts, with no chat, no text and no rater.

use std::collections::BTreeMap;

use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{ApiResult, internal, invalid_field};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, authorize_agent_write, tenant_tx};

const DEFAULT_DAYS: i32 = 30;
const MAX_DAYS: i32 = 365;

/// SQL condition on `chat_messages m` joined to its `chat_sessions s`: an answer a score can be
/// given to. The version is only there when a published agent finished the answer.
pub(super) const SCORABLE: &str = "m.role = 'assistant' AND m.status = 'active' \
     AND m.routed_agent_id IS NOT NULL AND m.agent_version_id IS NOT NULL AND NOT s.is_incognito";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScoreReason {
    Inaccurate,
    WrongLanguage,
    TooLong,
    Other,
}

impl ScoreReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Inaccurate => "inaccurate",
            Self::WrongLanguage => "wrong_language",
            Self::TooLong => "too_long",
            Self::Other => "other",
        }
    }

    pub(super) fn parse(value: &str) -> Option<Self> {
        [
            Self::Inaccurate,
            Self::WrongLanguage,
            Self::TooLong,
            Self::Other,
        ]
        .into_iter()
        .find(|reason| reason.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnswerScoreDto {
    pub helpful: bool,
    /// Why not; only with `helpful: false`.
    #[serde(default)]
    pub reason: Option<ScoreReason>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
pub(crate) struct FeedbackQuery {
    /// How many days back to count, 1 to 365; 30 when absent.
    days: Option<i32>,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeedbackReasonDto {
    /// `null` counts the answers marked not helpful without a reason.
    pub reason: Option<ScoreReason>,
    pub count: i64,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FeedbackVersionDto {
    /// `null` when the version no longer exists.
    pub version: Option<i32>,
    pub is_live: bool,
    pub helpful: i64,
    pub not_helpful: i64,
}

/// Counts only: who scored and what was said are not part of it.
#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentFeedbackDto {
    pub days: i32,
    pub helpful: i64,
    pub not_helpful: i64,
    /// Most common first.
    pub reasons: Vec<FeedbackReasonDto>,
    /// Newest first; versions without a score are absent.
    pub by_version: Vec<FeedbackVersionDto>,
}

#[utoipa::path(
    put, path = "/v1/chats/{id}/messages/{message_id}/score", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Chat session UUID v7"),
        ("message_id" = Uuid, Path, description = "The answer's message UUID v7"),
    ),
    request_body = AnswerScoreDto,
    responses(
        (status = 204, description = "Scored; a second score replaces the first"),
        (status = 400, description = "A reason only goes with an answer that did not help"),
        (status = 401),
        (status = 404, description = "Not an answer in the caller's chats that can be scored")
    )
)]
async fn score_answer(
    State(state): State<AppState>,
    Path((chat_id, message_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<AnswerScoreDto>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.helpful && body.reason.is_some() {
            return Err(invalid_field(
                "/reason",
                "not_allowed",
                "A reason only goes with an answer that did not help.",
            ));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        // The agent and version come from the stored answer, so a score cannot be aimed elsewhere.
        let stored = sqlx::query(&format!(
            "INSERT INTO answer_scores \
                 (tenant_id, message_id, agent_id, agent_version_id, helpful, reason) \
             SELECT m.tenant_id, m.id, m.routed_agent_id, m.agent_version_id, $4, $5 \
             FROM chat_messages m \
             JOIN chat_sessions s ON s.tenant_id = m.tenant_id AND s.id = m.session_id \
             WHERE m.id = $1 AND s.id = $2 AND s.user_id = $3 AND s.deleted_at IS NULL \
               AND {SCORABLE} \
             ON CONFLICT (tenant_id, message_id) DO UPDATE \
             SET helpful = EXCLUDED.helpful, reason = EXCLUDED.reason, updated_at = now()"
        ))
        .bind(message_id)
        .bind(chat_id)
        .bind(principal.user_id.as_uuid())
        .bind(body.helpful)
        .bind(body.reason.map(ScoreReason::as_str))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        if stored.rows_affected() == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/chats/{id}/messages/{message_id}/score", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Chat session UUID v7"),
        ("message_id" = Uuid, Path, description = "The answer's message UUID v7"),
    ),
    responses(
        (status = 204, description = "No score is left; repeating it changes nothing"),
        (status = 401)
    )
)]
async fn remove_score(
    State(state): State<AppState>,
    Path((chat_id, message_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        sqlx::query(
            "DELETE FROM answer_scores a USING chat_messages m, chat_sessions s \
             WHERE a.message_id = $1 AND m.tenant_id = a.tenant_id AND m.id = a.message_id \
               AND s.tenant_id = m.tenant_id AND s.id = m.session_id \
               AND s.id = $2 AND s.user_id = $3 AND s.deleted_at IS NULL",
        )
        .bind(message_id)
        .bind(chat_id)
        .bind(principal.user_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/agents/{id}/feedback", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7"), FeedbackQuery),
    responses(
        (status = 200, description = "Counts of scores and reasons, without chats or raters", body = AgentFeedbackDto),
        (status = 400, description = "days is out of range"),
        (status = 401),
        (status = 404, description = "Agent not found, or the caller may not edit it")
    )
)]
async fn agent_feedback(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(query): Query<FeedbackQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let days = query.days.unwrap_or(DEFAULT_DAYS);
        if !(1..=MAX_DAYS).contains(&days) {
            return Err(invalid_field(
                "/days",
                "out_of_range",
                "Choose between 1 and 365 days.",
            ));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize_agent_write(&mut tx, principal.user_id, id).await?;
        let live: Option<Uuid> = sqlx::query_scalar(
            "SELECT published_version_id FROM agents WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        // A chat its owner deleted still counts: the score says nothing about what was in it.
        let rows: Vec<ScoreGroup> = sqlx::query_as(
            "SELECT s.agent_version_id, v.version, s.helpful, s.reason, count(*)::bigint AS count \
             FROM answer_scores s \
             LEFT JOIN agent_versions v \
               ON v.tenant_id = s.tenant_id AND v.id = s.agent_version_id \
             WHERE s.agent_id = $1 AND s.created_at >= now() - make_interval(days => $2) \
             GROUP BY s.agent_version_id, v.version, s.helpful, s.reason",
        )
        .bind(id)
        .bind(days)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(summarize(days, live, rows)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[derive(Debug, sqlx::FromRow)]
struct ScoreGroup {
    agent_version_id: Uuid,
    version: Option<i32>,
    helpful: bool,
    reason: Option<String>,
    count: i64,
}

fn summarize(days: i32, live: Option<Uuid>, rows: Vec<ScoreGroup>) -> AgentFeedbackDto {
    let mut reasons: BTreeMap<Option<ScoreReason>, i64> = BTreeMap::new();
    let mut versions: BTreeMap<Uuid, FeedbackVersionDto> = BTreeMap::new();
    let (mut helpful, mut not_helpful) = (0_i64, 0_i64);
    for row in rows {
        let version = versions
            .entry(row.agent_version_id)
            .or_insert(FeedbackVersionDto {
                version: row.version,
                is_live: live == Some(row.agent_version_id),
                helpful: 0,
                not_helpful: 0,
            });
        if row.helpful {
            helpful = helpful.saturating_add(row.count);
            version.helpful = version.helpful.saturating_add(row.count);
        } else {
            not_helpful = not_helpful.saturating_add(row.count);
            version.not_helpful = version.not_helpful.saturating_add(row.count);
            let reason = row.reason.as_deref().and_then(ScoreReason::parse);
            let count = reasons.entry(reason).or_default();
            *count = count.saturating_add(row.count);
        }
    }
    let mut reasons: Vec<FeedbackReasonDto> = reasons
        .into_iter()
        .map(|(reason, count)| FeedbackReasonDto { reason, count })
        .collect();
    reasons.sort_by_key(|entry| (entry.reason.is_none(), std::cmp::Reverse(entry.count)));
    let mut by_version: Vec<FeedbackVersionDto> = versions.into_values().collect();
    by_version.sort_by_key(|entry| std::cmp::Reverse(entry.version));
    AgentFeedbackDto {
        days,
        helpful,
        not_helpful,
        reasons,
        by_version,
    }
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(score_answer, remove_score))
        .routes(routes!(agent_feedback))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(
        version: (Uuid, Option<i32>),
        helpful: bool,
        reason: Option<&str>,
        count: i64,
    ) -> ScoreGroup {
        ScoreGroup {
            agent_version_id: version.0,
            version: version.1,
            helpful,
            reason: reason.map(str::to_owned),
            count,
        }
    }

    #[test]
    fn counts_add_up_per_version_and_reason() {
        let (old, new) = ((Uuid::now_v7(), Some(5)), (Uuid::now_v7(), Some(6)));
        let dto = summarize(
            30,
            Some(new.0),
            vec![
                group(old, true, None, 4),
                group(old, false, Some("too_long"), 1),
                group(old, false, None, 2),
                group(new, true, None, 14),
                group(new, false, Some("inaccurate"), 3),
            ],
        );
        assert_eq!((dto.helpful, dto.not_helpful), (18, 6));
        let reasons: Vec<_> = dto.reasons.iter().map(|r| (r.reason, r.count)).collect();
        assert_eq!(
            reasons,
            [
                (Some(ScoreReason::Inaccurate), 3),
                (Some(ScoreReason::TooLong), 1),
                (None, 2),
            ],
            "answers without a reason come last"
        );
        let versions: Vec<_> = dto
            .by_version
            .iter()
            .map(|v| (v.version, v.is_live, v.helpful, v.not_helpful))
            .collect();
        assert_eq!(versions, [(Some(6), true, 14, 3), (Some(5), false, 4, 3)]);
    }

    #[test]
    fn every_reason_reads_back_as_it_was_stored() {
        for reason in [
            ScoreReason::Inaccurate,
            ScoreReason::WrongLanguage,
            ScoreReason::TooLong,
            ScoreReason::Other,
        ] {
            assert_eq!(ScoreReason::parse(reason.as_str()), Some(reason));
            assert_eq!(
                serde_json::to_value(reason).ok(),
                Some(serde_json::Value::from(reason.as_str()))
            );
        }
    }
}
