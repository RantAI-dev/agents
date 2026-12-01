//! Dry-run evaluation for the natural-language memory command bar.
//!
//! The preview answers "what would this command touch?" strictly by reading. It never opens a
//! write transaction and never deletes: the UI shows the affected cards and asks for an explicit
//! confirmation before `POST /v1/memories/command` runs the real, validated mutation.

use agents_kernel::{ApiError, ErrorCode};
use agents_memory::{MemorySection, slugify_memory_title};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::verify_project_access;
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::{ApiResult, internal};

// ---------------------------------------------------------------------------
// Dry-run preview for the natural-language command bar
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryCommandPreviewRequest {
    pub command: String,
    #[serde(default)]
    pub project_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AffectedMemoryCard {
    pub id: Uuid,
    pub title: String,
    pub section: String,
}

/// What `POST /v1/memories/command` would do, computed without writing a single row.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryCommandPreviewResponse {
    /// `create`, `update`, or `delete`.
    pub action: String,
    pub summary: String,
    pub affected_cards: Vec<AffectedMemoryCard>,
}

struct PreviewCard {
    card: AffectedMemoryCard,
    slug: String,
    project_id: Option<Uuid>,
}

/// Deterministic intent evaluation shared by the preview only.
///
/// It mirrors the no-LLM planner the command engine falls back to, so "preview" and "apply" agree
/// for the commands a user is most likely to type. Nothing here mutates state, and the applied
/// command still re-validates every card through `validate_memory_card`.
fn preview_command(
    command: &str,
    default_project: Option<Uuid>,
    existing: &[PreviewCard],
) -> MemoryCommandPreviewResponse {
    let trimmed = command.trim();
    let lower = trimmed.to_ascii_lowercase();
    let delete_target = lower
        .strip_prefix("forget ")
        .or_else(|| lower.strip_prefix("delete "))
        .or_else(|| lower.strip_prefix("remove "))
        .or_else(|| lower.strip_prefix("hapus "));
    if let Some(target) = delete_target {
        let needle = target.trim();
        let needle_slug = slugify_memory_title(needle);
        let affected = existing
            .iter()
            .filter(|card| {
                card.card.title.to_ascii_lowercase().contains(needle)
                    || (!needle_slug.is_empty() && card.slug.contains(&needle_slug))
            })
            .take(3)
            .map(|card| card.card.clone())
            .collect::<Vec<_>>();
        let summary = if affected.is_empty() {
            "No matching memory card would be deleted.".to_owned()
        } else {
            format!("This would delete {} memory card(s).", affected.len())
        };
        return MemoryCommandPreviewResponse {
            action: "delete".to_owned(),
            summary,
            affected_cards: affected,
        };
    }

    let (section, title) = if let Some((head, _rest)) = trimmed.split_once(':') {
        let head_lower = head.trim().to_ascii_lowercase();
        let section = if default_project.is_some() {
            MemorySection::Projects
        } else if head_lower.contains("pref")
            || head_lower.contains("profile")
            || head_lower == "you"
        {
            MemorySection::You
        } else if head_lower.contains("people")
            || head_lower.contains("person")
            || head_lower.contains("team")
        {
            MemorySection::People
        } else if head_lower.contains("area") || head_lower.contains("engagement") {
            MemorySection::Areas
        } else {
            MemorySection::Topics
        };
        (section, head.trim().chars().take(64).collect::<String>())
    } else {
        let section = if default_project.is_some() {
            MemorySection::Projects
        } else {
            MemorySection::Topics
        };
        (section, trimmed.chars().take(48).collect::<String>())
    };
    let slug = slugify_memory_title(&title);
    let existing_card = existing.iter().find(|card| {
        card.project_id == default_project
            && card.card.section == section.as_str()
            && !slug.is_empty()
            && card.slug == slug
    });
    match existing_card {
        Some(card) => MemoryCommandPreviewResponse {
            action: "update".to_owned(),
            summary: format!(
                "This would update the existing '{}' card in {}.",
                card.card.title,
                section.as_str()
            ),
            affected_cards: vec![card.card.clone()],
        },
        None => MemoryCommandPreviewResponse {
            action: "create".to_owned(),
            summary: format!("This would create a new card in {}.", section.as_str()),
            affected_cards: Vec::new(),
        },
    }
}

#[utoipa::path(
    post,
    path = "/v1/memories/command-preview",
    tag = "memory",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = MemoryCommandPreviewRequest,
    responses(
        (status = 200, description = "Dry-run of what the command would change; the database is untouched", body = MemoryCommandPreviewResponse),
        (status = 400, description = "Empty or oversized command"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Project not found or access revoked")
    )
)]
async fn memory_command_preview(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<MemoryCommandPreviewRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = crate::routes::authenticate(&state, &method, &uri, &headers).await?;
        let command = body.command.trim();
        if command.is_empty() || command.chars().count() > 1200 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        let mut tx = pool
            .begin_tenant(principal.tenant_id, Some(principal.user_id))
            .await
            .map_err(|_| internal())?;
        if let Some(pid) = body.project_id
            && verify_project_access(&mut tx, principal.user_id, pid)
                .await?
                .is_none()
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let rows = sqlx::query_as::<_, (Uuid, String, String, String, Option<Uuid>)>(
            "SELECT id, title, section, slug, project_id FROM memory_entries \
             WHERE user_id = $1 AND superseded_at IS NULL \
               AND ($2::uuid IS NULL OR project_id = $2::uuid) \
             ORDER BY updated_at DESC, id DESC LIMIT 80",
        )
        .bind(principal.user_id.as_uuid())
        .bind(body.project_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let mut existing = Vec::with_capacity(rows.len());
        for row in rows {
            // A revoked project must not leak its card titles into a preview, exactly as in the
            // list endpoint.
            if let Some(pid) = row.4
                && verify_project_access(&mut tx, principal.user_id, pid)
                    .await?
                    .is_none()
            {
                continue;
            }
            existing.push(PreviewCard {
                card: AffectedMemoryCard {
                    id: row.0,
                    title: row.1,
                    section: row.2,
                },
                slug: row.3,
                project_id: row.4,
            });
        }
        // Read-only: commit the (empty) transaction so the connection is released promptly.
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(preview_command(command, body.project_id, &existing)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(memory_command_preview))
}
