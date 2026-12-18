//! Motion storyboard checkpoint routes: read/list the agent's storyboard, edit it with OCC and
//! start Create draft to build Motion v1 (§3).

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_worker::motion::RETRY_AFTER_MS;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::idempotency;
use super::motion_storyboard_dto::{
    CreateMotionStoryboardDraftRequest, MotionStoryboardAudio, MotionStoryboardDto,
    MotionStoryboardPage, MotionStoryboardQuery, MotionStoryboardShot,
    UpdateMotionStoryboardRequest,
};
use super::motion_storyboard_validate::validate_storyboard_content;
use super::prism_comment_support::page_limit;
use super::shared::{authenticate, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::internal;
use agents_worker::motion::StoryboardClaim;

#[derive(Debug, sqlx::FromRow)]
struct StoryboardRow {
    id: Uuid,
    chat_id: Uuid,
    message_id: Uuid,
    ordinal: i32,
    title: String,
    revision: i32,
    state: String,
    shots_json: Value,
    audio_json: Value,
    assumptions_json: Value,
    design_system_id: Option<Uuid>,
    created_prism_id: Option<Uuid>,
    created_version: Option<i32>,
    error_code: Option<String>,
    diagnostics_json: Value,
    model: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

const STORYBOARD_SELECT: &str = "SELECT id, chat_id, message_id, ordinal, title, revision, state, \
    shots_json, audio_json, assumptions_json, design_system_id, created_prism_id, created_version, \
    error_code, diagnostics_json, model, created_at, updated_at \
    FROM prism_motion_storyboards";

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn storyboard_dto(row: &StoryboardRow) -> Result<MotionStoryboardDto, ApiError> {
    let shots: Vec<MotionStoryboardShot> =
        serde_json::from_value(row.shots_json.clone()).map_err(|_| internal())?;
    let audio: MotionStoryboardAudio =
        serde_json::from_value(row.audio_json.clone()).map_err(|_| internal())?;
    let assumptions: Vec<String> =
        serde_json::from_value(row.assumptions_json.clone()).map_err(|_| internal())?;
    let diagnostics: Vec<String> =
        serde_json::from_value(row.diagnostics_json.clone()).map_err(|_| internal())?;
    Ok(MotionStoryboardDto {
        id: row.id,
        chat_id: row.chat_id,
        message_id: row.message_id,
        ordinal: row.ordinal,
        title: row.title.clone(),
        revision: row.revision,
        state: row.state.clone(),
        shots,
        audio,
        assumptions,
        design_system_id: row.design_system_id,
        prism_id: row.created_prism_id,
        version: row.created_version,
        error_code: row.error_code.clone(),
        diagnostics,
        retry_after_ms: (row.state == "building").then_some(RETRY_AFTER_MS),
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
    })
}

async fn require_owned_chat(
    conn: &mut PgConnection,
    tenant: Uuid,
    user: Uuid,
    chat_id: Uuid,
) -> Result<(), ApiError> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_sessions \
         WHERE tenant_id = $1 AND id = $2 AND user_id = $3 AND deleted_at IS NULL \
           AND NOT is_incognito)",
    )
    .bind(tenant)
    .bind(chat_id)
    .bind(user)
    .fetch_one(&mut *conn)
    .await
    .map_err(|_| internal())?;
    if exists {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::NotFound))
    }
}

async fn load_storyboard(
    conn: &mut PgConnection,
    tenant: Uuid,
    chat_id: Uuid,
    storyboard_id: Uuid,
    for_update: bool,
) -> Result<Option<StoryboardRow>, ApiError> {
    let lock = if for_update { " FOR UPDATE" } else { "" };
    let sql =
        format!("{STORYBOARD_SELECT} WHERE tenant_id = $1 AND chat_id = $2 AND id = $3{lock}");
    sqlx::query_as::<_, StoryboardRow>(&sql)
        .bind(tenant)
        .bind(chat_id)
        .bind(storyboard_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| internal())
}

fn revision_conflict(latest_revision: i32) -> ApiError {
    ApiError::new(ErrorCode::PrismConflict)
        .message("The storyboard changed. Refresh it and try again.")
        .details(json!({ "latestRevision": latest_revision }))
}

#[utoipa::path(
    get, path = "/v1/chats/{id}/motion/storyboards", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path, description = "Chat session UUID v7"),
        ("limit" = Option<i64>, Query), ("cursor" = Option<Uuid>, Query),
        ("messageId" = Option<Uuid>, Query)
    ),
    responses(
        (status = 200, body = MotionStoryboardPage),
        (status = 400), (status = 401), (status = 404)
    )
)]
async fn list_motion_storyboards(
    State(state): State<AppState>,
    Path(chat_id): Path<Uuid>,
    Query(query): Query<MotionStoryboardQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let limit = page_limit(query.limit)?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_owned_chat(tx.conn(), tenant, principal.user_id.as_uuid(), chat_id).await?;
        let sql = format!(
            "{STORYBOARD_SELECT} WHERE tenant_id = $1 AND chat_id = $2 \
             AND ($3::uuid IS NULL OR message_id = $3) \
             AND ($4::uuid IS NULL OR id < $4) \
             ORDER BY id DESC LIMIT $5"
        );
        let mut rows = sqlx::query_as::<_, StoryboardRow>(&sql)
            .bind(tenant)
            .bind(chat_id)
            .bind(query.message_id)
            .bind(query.cursor)
            .bind(limit.saturating_add(1))
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
        let has_more = i64::try_from(rows.len()).unwrap_or(0) > limit;
        if has_more {
            rows.truncate(usize::try_from(limit).unwrap_or(0));
        }
        let next_cursor = rows.last().map(|row| row.id).filter(|_| has_more);
        let data = rows
            .iter()
            .map(storyboard_dto)
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(MotionStoryboardPage { data, next_cursor }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/chats/{id}/motion/storyboards/{storyboardId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("storyboardId" = Uuid, Path)),
    responses(
        (status = 200, body = MotionStoryboardDto),
        (status = 400), (status = 401), (status = 404)
    )
)]
async fn get_motion_storyboard(
    State(state): State<AppState>,
    Path((chat_id, storyboard_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_owned_chat(tx.conn(), tenant, principal.user_id.as_uuid(), chat_id).await?;
        let Some(row) = load_storyboard(tx.conn(), tenant, chat_id, storyboard_id, false).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let dto = storyboard_dto(&row)?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    put, path = "/v1/chats/{id}/motion/storyboards/{storyboardId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("storyboardId" = Uuid, Path)),
    request_body = UpdateMotionStoryboardRequest,
    responses(
        (status = 200, body = MotionStoryboardDto),
        (status = 400), (status = 401), (status = 404), (status = 409)
    )
)]
async fn update_motion_storyboard(
    State(state): State<AppState>,
    Path((chat_id, storyboard_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let raw_body = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_owned_chat(tx.conn(), tenant, principal.user_id.as_uuid(), chat_id).await?;
        let Some(existing) =
            load_storyboard(tx.conn(), tenant, chat_id, storyboard_id, false).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut resolved_body = raw_body;
        crate::routes_assets::motion::resolve_storyboard_value_refs(
            &mut tx,
            &state.storage,
            &principal,
            crate::routes_assets::motion::MotionTurnScope {
                run_id: None,
                chat_id: Some(chat_id),
                message_id: Some(existing.message_id),
            },
            &mut resolved_body,
        )
        .await
        .map_err(|err| {
            if err.code == ErrorCode::InvalidRequest {
                err
            } else {
                invalid()
            }
        })?;
        let body: UpdateMotionStoryboardRequest =
            serde_json::from_value(resolved_body).map_err(|_| invalid())?;
        if body.expected_revision <= 0 {
            return Err(invalid());
        }
        super::motion_admission::admit_storyboard_revision(
            tx.conn(),
            tenant,
            chat_id,
            storyboard_id,
            body.expected_revision,
        )
        .await?;
        let Some(row) =
            load_storyboard(tx.conn(), tenant, chat_id, storyboard_id, false).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if row.revision != body.expected_revision {
            return Err(revision_conflict(row.revision));
        }
        if !matches!(row.state.as_str(), "draft" | "failed") {
            return Err(ApiError::new(ErrorCode::Conflict)
                .message("The storyboard is being built or already built and cannot be edited."));
        }
        validate_storyboard_content(
            &mut tx,
            &principal,
            &body.title,
            &body.shots,
            &body.audio,
            &body.assumptions,
        )
        .await?;
        let shots_json = serde_json::to_value(&body.shots).map_err(|_| internal())?;
        let audio_json = serde_json::to_value(&body.audio).map_err(|_| internal())?;
        let assumptions_json =
            serde_json::to_value(&body.assumptions).map_err(|_| internal())?;
        let saved: Option<StoryboardRow> = sqlx::query_as(
            "UPDATE prism_motion_storyboards \
             SET title = $4, shots_json = $5, audio_json = $6, assumptions_json = $7, \
                 revision = revision + 1, state = CASE WHEN state = 'failed' THEN 'draft' ELSE state END, \
                 error_code = NULL, diagnostics_json = '[]'::jsonb, updated_at = now() \
             WHERE tenant_id = $1 AND chat_id = $2 AND id = $3 AND revision = $8 \
             RETURNING id, chat_id, message_id, ordinal, title, revision, state, shots_json, \
                       audio_json, assumptions_json, design_system_id, created_prism_id, \
                       created_version, error_code, diagnostics_json, model, created_at, updated_at",
        )
        .bind(tenant)
        .bind(chat_id)
        .bind(storyboard_id)
        .bind(body.title.trim())
        .bind(shots_json)
        .bind(audio_json)
        .bind(assumptions_json)
        .bind(body.expected_revision)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(saved) = saved else {
            return Err(revision_conflict(body.expected_revision));
        };
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                ip_addr: None,
                request_id: request_id::current(),
                action: "prism.motion.storyboard.updated".to_owned(),
                resource_kind: "chat".to_owned(),
                resource_id: Some(chat_id),
                outcome: AuditOutcome::Allowed,
                metadata: json!({
                    "storyboardId": storyboard_id,
                    "revision": saved.revision,
                    "shotCount": serde_json::from_value::<Vec<Value>>(saved.shots_json.clone()).map(|items| items.len()).unwrap_or(0),
                }),
            },
        )
        .await
        .map_err(|_| internal())?;
        let dto = storyboard_dto(&saved)?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post, path = "/v1/chats/{id}/motion/storyboards/{storyboardId}/draft", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path),
        ("storyboardId" = Uuid, Path),
        ("Idempotency-Key" = String, Header, description = "Scopes replay of one draft request")
    ),
    request_body = CreateMotionStoryboardDraftRequest,
    responses(
        (status = 202, body = MotionStoryboardDto),
        (status = 400, description = "Missing Idempotency-Key or invalid request"),
        (status = 401), (status = 404), (status = 409)
    )
)]
async fn create_motion_storyboard_draft(
    State(state): State<AppState>,
    Path((chat_id, storyboard_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<
        Json<CreateMotionStoryboardDraftRequest>,
        axum::extract::rejection::JsonRejection,
    >,
) -> Response {
    let req_id = request_id::current();
    let body = match super::motion_body::parse_json(payload) {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        require_owned_chat(tx.conn(), tenant, principal.user_id.as_uuid(), chat_id).await?;
        // Fresh authorization of the live target must precede replay; switch and revision checks
        // follow replay so a committed retry still returns its original response once.
        if load_storyboard(tx.conn(), tenant, chat_id, storyboard_id, false)
            .await?
            .is_none()
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let payload = json!({ "expectedRevision": body.expected_revision });
        let scope_key = idempotency::Scope {
            actor: format!("user:{}", principal.user_id.as_uuid()),
            action: "prism.motion.storyboard.draft",
            resource: format!("chat:{chat_id}:storyboard:{storyboard_id}"),
            key,
            request_sha256: idempotency::request_hash(&payload)?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope_key).await? {
            return Ok(idempotency::replay_response(replay));
        }
        super::motion_admission::admit_storyboard_revision(
            tx.conn(),
            tenant,
            chat_id,
            storyboard_id,
            body.expected_revision,
        )
        .await?;
        let Some(row) = load_storyboard(tx.conn(), tenant, chat_id, storyboard_id, false).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if row.revision != body.expected_revision {
            return Err(revision_conflict(row.revision));
        }
        let mut claim: Option<StoryboardClaim> = None;
        if matches!(row.state.as_str(), "draft" | "failed") {
            let model =
                super::motion_proposals::version_model_or_default(&state, row.model.as_deref());
            let claimed: (i32, DateTime<Utc>) = sqlx::query_as(
                "UPDATE prism_motion_storyboards \
                 SET state = 'building', \
                     attempts = CASE WHEN state = 'failed' THEN 1 ELSE attempts + 1 END, \
                     claimed_at = now(), model = $4, error_code = NULL, \
                     diagnostics_json = '[]'::jsonb, updated_at = now() \
                 WHERE tenant_id = $1 AND chat_id = $2 AND id = $3 \
                 RETURNING attempts, claimed_at",
            )
            .bind(tenant)
            .bind(chat_id)
            .bind(storyboard_id)
            .bind(model.as_deref())
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            claim = Some(StoryboardClaim {
                attempts: claimed.0,
                claimed_at: claimed.1,
            });
            AuditStore::record(
                &mut tx,
                &AuditRecordInput {
                    actor_user_id: Some(principal.user_id),
                    ip_addr: None,
                    request_id: request_id::current(),
                    action: "prism.motion.storyboard.draft_requested".to_owned(),
                    resource_kind: "chat".to_owned(),
                    resource_id: Some(chat_id),
                    outcome: AuditOutcome::Allowed,
                    metadata: json!({
                        "storyboardId": storyboard_id,
                        "revision": row.revision,
                    }),
                },
            )
            .await
            .map_err(|_| internal())?;
        }
        let current = load_storyboard(tx.conn(), tenant, chat_id, storyboard_id, false)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let dto = storyboard_dto(&current)?;
        let body_value = serde_json::to_value(&dto).map_err(|_| internal())?;
        idempotency::store(tx.conn(), tenant, &scope_key, 202, &body_value).await?;
        tx.commit().await.map_err(|_| internal())?;
        if let Some(claim) = claim {
            super::motion_storyboard_generate::spawn_draft(
                state.clone(),
                principal.actor(),
                storyboard_id,
                claim,
            );
        }
        Ok((StatusCode::ACCEPTED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(crate) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_motion_storyboards))
        .routes(routes!(get_motion_storyboard))
        .routes(routes!(update_motion_storyboard))
        .routes(routes!(create_motion_storyboard_draft))
        .layer(axum::extract::DefaultBodyLimit::max(
            super::motion_body::MOTION_JSON_BODY_LIMIT,
        ))
}
