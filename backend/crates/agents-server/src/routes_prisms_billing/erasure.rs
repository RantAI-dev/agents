//! GDPR/ISO 27701 tenant erasure requests with a mandatory grace window.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_worker::erasure::{ErasureError, ErasurePolicy, ErasureState, request_erasure};
use agents_worker::queue::enqueue_job;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde_json::json;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::dto::{ErasureRequest, ErasureResponse};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;

#[utoipa::path(
    post,
    path = "/v1/admin/erasure",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = ErasureRequest,
    responses(
        (status = 200, description = "Erasure requested; 30-day grace started", body = ErasureResponse),
        (status = 403, description = "Caller lacks erasure.write"),
        (status = 409, description = "A legal hold vetoes erasure"),
        (status = 401, description = "Authentication required")
    )
)]
async fn request_tenant_erasure(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(_body): Json<ErasureRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    if authorize(
        &mut tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "admin".to_owned(),
            permission: "erasure.write".to_owned(),
            resource_kind: "tenant".to_owned(),
            resource_id: principal.tenant_id.as_uuid(),
            required_level: AccessLevel::Admin,
            target_org_unit_id: None,
        },
        ErrorCode::PermissionDenied,
    )
    .await
    .is_err()
    {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::PermissionDenied).into_response(&req_id);
    }
    let row: Option<(i32, bool, String, Option<DateTime<Utc>>)> = match sqlx::query_as(
        "SELECT retention_days, legal_hold, erasure_state, erasure_requested_at \
         FROM tenant_retention_policies WHERE tenant_id = $1",
    )
    .bind(principal.tenant_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let policy = match row {
        Some((retention_days, legal_hold, state_value, requested_at)) => {
            let Ok(current_state) = ErasureState::try_from(state_value.as_str()) else {
                return ApiError::new(ErrorCode::Internal).into_response(&req_id);
            };
            ErasurePolicy {
                tenant_id: principal.tenant_id,
                retention_days,
                legal_hold,
                state: current_state,
                requested_at,
            }
        }
        None => ErasurePolicy::new(principal.tenant_id, 365, false),
    };
    let now = Utc::now();
    let policy = match request_erasure(policy, now) {
        Ok(value) => value,
        Err(ErasureError::LegalHoldActive) => {
            let _ = tx.rollback().await;
            return ApiError::new(ErrorCode::Conflict).into_response(&req_id);
        }
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if sqlx::query(
        "INSERT INTO tenant_retention_policies \
           (tenant_id, retention_days, legal_hold, erasure_state, erasure_requested_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, now()) \
         ON CONFLICT (tenant_id) DO UPDATE SET \
           erasure_state = EXCLUDED.erasure_state, \
           erasure_requested_at = EXCLUDED.erasure_requested_at, \
           updated_at = now()",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(policy.retention_days)
    .bind(policy.legal_hold)
    .bind(policy.state.as_str())
    .bind(policy.requested_at)
    .execute(tx.conn())
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    if AuditStore::record(
        &mut tx,
        &AuditRecordInput {
            actor_user_id: Some(principal.user_id),
            action: "admin.erasure.requested".to_owned(),
            resource_kind: "tenant".to_owned(),
            resource_id: Some(principal.tenant_id.as_uuid()),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: req_id.clone(),
            metadata: json!({ "state": policy.state.as_str() }),
        },
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    let requested_at = policy.requested_at.unwrap_or(now);
    let state_name = policy.state.as_str().to_owned();
    match tx.commit().await {
        Ok(()) => {}
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
    let Some(pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    if enqueue_job(
        pool,
        principal.tenant_id,
        principal.user_id,
        "tenant.erasure",
        json!({ "tenantId": principal.tenant_id, "state": state_name }),
    )
    .await
    .is_err()
    {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    }
    Json(ErasureResponse {
        state: state_name,
        requested_at: format_iso_utc(requested_at),
    })
    .into_response()
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(request_tenant_erasure))
}
