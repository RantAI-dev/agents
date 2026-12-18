//! `POST /v1/image-generation-proposals/{id}/decline`: dismiss a proposal and invalidate its quote.

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode};
use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::DeclineImageGenerationRequest;
use super::store::{load_proposal_dtos_for_chat, load_proposal_for_update};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::idempotency;
use crate::routes_prisms_billing::motion_body::parse_json;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(decline_image_generation))
}

fn conflict_reason(reason: &'static str) -> ApiError {
    ApiError::new(ErrorCode::Conflict).details(json!({ "reason": reason }))
}

async fn lock_live_chat_owner(
    tx: &mut TenantTx<'_>,
    chat_id: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(
        "SELECT user_id FROM chat_sessions \
         WHERE tenant_id = $1 AND id = $2 \
           AND deleted_at IS NULL AND NOT is_incognito \
           AND (expires_at IS NULL OR expires_at > now()) FOR UPDATE",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(chat_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

#[utoipa::path(
    post,
    path = "/v1/image-generation-proposals/{id}/decline",
    tag = "image-generation",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Image generation proposal UUID v7")),
    request_body = DeclineImageGenerationRequest,
    responses(
        (status = 200, description = "Proposal declined; repeating the call returns the same state", body = super::dto::ImageProposalDto),
        (status = 400, description = "Invalid reason or missing Idempotency-Key"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Proposal not found for this caller"),
        (status = 409, description = "Proposal was already approved or idempotency conflict")
    )
)]
async fn decline_image_generation(
    State(state): State<AppState>,
    Path(proposal_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<DeclineImageGenerationRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let body = parse_json(payload)?;
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let key = idempotency::optional_key(&headers)?
            .ok_or_else(|| ApiError::new(ErrorCode::IdempotencyKeyRequired))?;
        let tenant = principal.tenant_id.as_uuid();
        let actor = principal.user_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        let chat_id: Option<Uuid> = sqlx::query_scalar(
            "SELECT chat_id FROM image_generation_proposals \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(proposal_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(chat_id) = chat_id else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(chat_owner) = lock_live_chat_owner(&mut tx, chat_id).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(proposal) = load_proposal_for_update(&mut tx, proposal_id).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        // The proposal actor must own its live chat; any other caller sees it as absent.
        if proposal.actor_user_id != actor || chat_owner != actor || proposal.chat_id != chat_id {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let payload_value = serde_json::to_value(&body).map_err(|_| internal())?;
        let scope = idempotency::Scope {
            actor: format!("user:{actor}"),
            action: "image_generation.decline",
            resource: format!("proposal:{proposal_id}"),
            key,
            request_sha256: idempotency::request_hash(&payload_value)?,
        };
        if let Some(replay) = idempotency::begin(tx.conn(), tenant, &scope).await? {
            tx.commit().await.map_err(|_| internal())?;
            return Ok(idempotency::replay_response(replay));
        }
        if matches!(proposal.state.as_str(), "approved" | "consumed") {
            return Err(conflict_reason("proposal_approved"));
        }
        if proposal.state != "declined" {
            sqlx::query(
                "UPDATE image_generation_proposals \
                 SET state = 'declined', declined_reason = $3, declined_at = now(), \
                     updated_at = now() \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant)
            .bind(proposal_id)
            .bind(body.reason.as_str())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            sqlx::query(
                "UPDATE image_generation_quotes \
                 SET superseded_at = now(), updated_at = now() \
                 WHERE tenant_id = $1 AND proposal_id = $2 \
                   AND superseded_at IS NULL AND consumed_by_job_id IS NULL",
            )
            .bind(tenant)
            .bind(proposal_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            AuditStore::record(
                &mut tx,
                &AuditRecordInput {
                    actor_user_id: Some(principal.user_id),
                    ip_addr: None,
                    request_id: req_id.clone(),
                    action: "image_generation.declined".to_owned(),
                    resource_kind: "image_generation_proposal".to_owned(),
                    resource_id: Some(proposal_id),
                    outcome: AuditOutcome::Allowed,
                    metadata: json!({
                        "reason": body.reason.as_str(),
                        "chatId": chat_id,
                    }),
                },
            )
            .await
            .map_err(|_| internal())?;
        }
        let mut proposals =
            load_proposal_dtos_for_chat(&mut tx, chat_id, actor, &[proposal_id]).await?;
        let dto = proposals.remove(&proposal_id).ok_or_else(internal)?;
        let value = serde_json::to_value(&dto).map_err(|_| internal())?;
        idempotency::store(tx.conn(), tenant, &scope, 200, &value).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::OK, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
