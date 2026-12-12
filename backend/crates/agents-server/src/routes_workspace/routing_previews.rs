//! Routing-preview HTTP (`docs/design/routing-examples.md`): start, read and cancel a paired
//! evaluation of a proposed example. The job reuses the routing job kind and fence; the
//! evaluation itself lives in [`super::routing_preview_runner`]. Every route needs the
//! AI-policy permission, and validation matches an example add.

use agents_kernel::{ApiError, ErrorCode, FieldError};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{ApiResult, internal};
use super::routing_eval::{RoutingCaseRow, load_context, routing_suite_sha256};
use super::routing_examples::{
    MAX_WORKSPACE_EXAMPLES_PER_AGENT, card_has_text, mask_example, proposal_card,
    validate_example_text,
};
use super::routing_preview_dto::{RoutingPreviewDto, StartRoutingPreviewRequest};
use super::routing_preview_read::{
    PREVIEW_ROW_COLUMNS, PreviewRow, preview_dto_with_results, preview_exists,
};
use super::routing_test_runner::{ROUTING_JOB_KIND, reconcile_stale_routing_runs};
use super::routing_tests::{db_code, require_permission, validate_engine};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

fn invalid_field(field: &str, code: &'static str, message: &str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(field, code, message)])
}

#[utoipa::path(
    post, path = "/v1/admin/routing/previews", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = StartRoutingPreviewRequest,
    responses(
        (status = 202, description = "Routing preview queued", body = RoutingPreviewDto),
        (status = 400, description = "Invalid text, duplicate, agent not usable, the 8-example cap, or an unknown source case"),
        (status = 401),
        (status = 403),
        (status = 409, description = "A routing test run or preview is already active for this tenant")
    )
)]
async fn start_routing_preview(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<StartRoutingPreviewRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let trimmed = validate_example_text(&body.text)?;
        validate_engine(&state, body.engine)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        let context = load_context(&mut tx, &principal).await?;
        let card = proposal_card(&context, body.agent_id)?.clone();
        let masked = mask_example(&state, principal.tenant_id, &context.ai_policy, &trimmed)?;
        if card_has_text(&card, &masked) {
            return Err(invalid_field(
                "/text",
                "duplicate",
                "This agent already has that example.",
            ));
        }
        let count: i64 =
            sqlx::query_scalar("SELECT count(*)::bigint FROM routing_examples WHERE agent_id = $1")
                .bind(body.agent_id)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
        if count >= MAX_WORKSPACE_EXAMPLES_PER_AGENT {
            return Err(invalid_field(
                "/agentId",
                "too_many",
                "At most 8 workspace examples per agent.",
            ));
        }
        if let Some(source_case_id) = body.source_case_id {
            // Locked before retention prunes old previews, the order a deletion of this test takes.
            let exists = sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM routing_test_cases WHERE id = $1 FOR KEY SHARE",
            )
            .bind(source_case_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .is_some();
            if !exists {
                return Err(invalid_field(
                    "/sourceCaseId",
                    "invalid_value",
                    "Choose a saved routing test in this workspace.",
                ));
            }
        }
        reconcile_stale_routing_runs(&mut tx)
            .await
            .map_err(|_| internal())?;
        let cases: Vec<RoutingCaseRow> = sqlx::query_as(
            "SELECT id, message, expected_kind, expected_agent_id FROM routing_test_cases \
             ORDER BY created_at ASC, id ASC",
        )
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        let hash = routing_suite_sha256(&cases);
        let total = i32::try_from(cases.len()).unwrap_or(0);
        let preview_id = Uuid::now_v7();
        let row: PreviewRow = sqlx::query_as(&format!(
            "INSERT INTO routing_test_runs \
               (id, tenant_id, status, engine, policy_version, suite_sha256, total_cases, \
                proposal_agent_id, proposal_text, source_case_id, created_by) \
             VALUES ($1, $2, 'queued', $3, $4, $5, $6, $7, $8, $9, $10) \
             RETURNING {PREVIEW_ROW_COLUMNS}"
        ))
        .bind(preview_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(body.engine.map(|engine| engine.label()))
        .bind(context.ai_policy.version)
        .bind(hash)
        .bind(total)
        .bind(body.agent_id)
        .bind(&masked)
        .bind(body.source_case_id)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|error| {
            if db_code(&error).as_deref() == Some("23505") {
                ApiError::new(ErrorCode::RoutingRunActive)
            } else {
                internal()
            }
        })?;
        // Preview row and job commit together, like runs; the shared one-active index
        // means a preview and a run can never overlap.
        let job_id = agents_worker::queue::enqueue_job_in_tx(
            &mut tx,
            principal.tenant_id,
            principal.user_id,
            ROUTING_JOB_KIND,
            json!({"runId": preview_id}),
        )
        .await
        .map_err(|_| internal())?;
        sqlx::query("UPDATE routing_test_runs SET job_id = $1 WHERE id = $2")
            .bind(job_id)
            .bind(preview_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        let dto = preview_dto_with_results(&mut tx, &principal, row).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::ACCEPTED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/admin/routing/previews/{id}", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Routing preview UUID v7")),
    responses(
        (status = 200, description = "Routing preview", body = RoutingPreviewDto),
        (status = 401),
        (status = 403),
        (status = 404, description = "Preview not found for this caller")
    )
)]
async fn get_routing_preview(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        reconcile_stale_routing_runs(&mut tx)
            .await
            .map_err(|_| internal())?;
        let row: PreviewRow = sqlx::query_as(&format!(
            "SELECT {PREVIEW_ROW_COLUMNS} FROM routing_test_runs \
             WHERE id = $1 AND proposal_agent_id IS NOT NULL"
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let dto = preview_dto_with_results(&mut tx, &principal, row).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/admin/routing/previews/{id}/cancel", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Routing preview UUID v7")),
    responses(
        (status = 200, description = "Routing preview cancelled", body = RoutingPreviewDto),
        (status = 401),
        (status = 403),
        (status = 404, description = "Preview not found for this caller"),
        (status = 409, description = "The preview has already finished")
    )
)]
async fn cancel_routing_preview(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_permission(&mut tx, &principal).await?;
        let row: Option<PreviewRow> = sqlx::query_as(&format!(
            "UPDATE routing_test_runs \
             SET status = 'cancelled', finished_at = now(), updated_at = now() \
             WHERE id = $1 AND proposal_agent_id IS NOT NULL \
               AND status IN ('queued', 'running') RETURNING {PREVIEW_ROW_COLUMNS}"
        ))
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if let Some(row) = row {
            let dto = preview_dto_with_results(&mut tx, &principal, row).await?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok(Json(dto).into_response());
        }
        if preview_exists(&mut tx, id).await? {
            Err(ApiError::new(ErrorCode::Conflict))
        } else {
            Err(ApiError::new(ErrorCode::NotFound))
        }
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(start_routing_preview))
        .routes(routes!(get_routing_preview))
        .routes(routes!(cancel_routing_preview))
}
