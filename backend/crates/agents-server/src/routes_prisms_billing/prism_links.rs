//! Authenticated creation of 256-bit public Prism links.

use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_prism::generate_public_share_token;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Utc};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{CreatePublicLinkRequest, PublicLinkResponse};
use super::shared::{
    authenticate, authorize, prism_current_version, prism_version_exists, tenant_tx,
};
use crate::http::request_id;
use crate::{AppState, Edition};

const DEFAULT_CONTENT_ORIGIN: &str = "https://rantaiusercontent.com";

pub(super) fn resolve_public_link_base(state: &AppState, headers: &HeaderMap) -> String {
    let configured = state.content_origin_base.trim_end_matches('/');
    if configured != DEFAULT_CONTENT_ORIGIN || state.edition != Edition::Onprem {
        return configured.to_owned();
    }
    if let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|o| o.starts_with("http://") || o.starts_with("https://"))
    {
        return origin.trim_end_matches('/').to_owned();
    }
    configured.to_owned()
}

#[utoipa::path(
    post,
    path = "/v1/prisms/{id}/public-links",
    tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Prism UUID v7")),
    request_body = CreatePublicLinkRequest,
    responses(
        (status = 200, description = "Opaque 256-bit public link; only its hash is stored", body = PublicLinkResponse),
        (status = 400, description = "Invalid TTL"),
        (status = 404, description = "Missing, ungranted, or cross-tenant prism"),
        (status = 409, description = "Public links are not available for Motion Prisms yet")
    )
)]
async fn create_public_link(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreatePublicLinkRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    // Honest TTL bounds matching SharePopover: 1 minute .. 30 days (default 7 days).
    let ttl = body.ttl_seconds.unwrap_or(604_800).clamp(60, 2_592_000);
    let (token, hash) = generate_public_share_token();
    let expires_at = Utc::now().checked_add_signed(Duration::seconds(ttl));
    let version: i32 = {
        let mut tx = match tenant_tx(&state, &principal).await {
            Ok(value) => value,
            Err(err) => return err.into_response(&req_id),
        };
        let prism_exists: Option<(Uuid, String)> = match sqlx::query_as(
            "SELECT id, kind FROM prisms \
             WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR SHARE",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        {
            Ok(value) => value,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
        let Some((_, prism_kind)) = prism_exists else {
            return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
        };
        // M6: Public internet publishing requires Admin level on the prism + audit trail.
        if authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.share".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::Admin,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await
        .is_err()
        {
            return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
        }
        // Motion public delivery must be a pinned published proof, never editable scene source.
        if prism_kind == "motion" {
            return ApiError::new(ErrorCode::Conflict)
                .message("Public links aren't available for Motion yet. Invite people instead.")
                .into_response(&req_id);
        }
        // A link with no version named shows the Prism's published head.
        let version = match body.version {
            Some(requested) if requested >= 1 => {
                let exists = match prism_version_exists(
                    &mut tx,
                    principal.tenant_id.as_uuid(),
                    id,
                    requested,
                )
                .await
                {
                    Ok(v) => v,
                    Err(err) => return err.into_response(&req_id),
                };
                if !exists {
                    return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
                }
                requested
            }
            Some(_) => return ApiError::new(ErrorCode::InvalidRequest).into_response(&req_id),
            None => match prism_current_version(&mut tx, principal.tenant_id.as_uuid(), id).await {
                Ok(Some(version)) => version,
                Ok(None) => {
                    return ApiError::new(ErrorCode::Conflict)
                        .message("This Prism has no published version to share yet.")
                        .into_response(&req_id);
                }
                Err(err) => return err.into_response(&req_id),
            },
        };
        // M8: Persist via narrow SECURITY DEFINER function inside TenantTx (zero maintenance pool).
        if sqlx::query("SELECT create_prism_public_link_for_app($1, $2, $3, $4)")
            .bind(hash.as_slice())
            .bind(id)
            .bind(version)
            .bind(expires_at)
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
                action: "prism.public_link.created".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: req_id.clone(),
                metadata: serde_json::json!({ "version": version }),
            },
        )
        .await
        .is_err()
        {
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
        match tx.commit().await {
            Ok(()) => version,
            Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
        }
    };
    let base = resolve_public_link_base(&state, &headers);
    let url = format!("{base}/s/{token}");
    Json(PublicLinkResponse {
        token,
        url,
        version,
        expires_at: expires_at.map(format_iso_utc),
    })
    .into_response()
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(create_public_link))
}
