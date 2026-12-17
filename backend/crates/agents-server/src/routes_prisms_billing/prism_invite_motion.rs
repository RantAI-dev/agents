//! `GET /s/invite/{token}/motion`: the invited version's scene for a Motion invite review (§7).
//!
//! The engine runs in the invitee's browser and needs the scene to draw and hit-test frames, so
//! this hands out the invited version's scene and nothing newer: no other version, proposal or
//! export job is reachable from an invite token.

use agents_kernel::{ApiError, ErrorCode, TenantId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use super::dto::MotionVersionIdentityDto;
use super::prism_invite_comments::{invite_scope, resolve_invite_tenant, valid_invite_token_shape};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::internal;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InviteMotionDto {
    title: String,
    version: i32,
    /// The saved scene JSON of the invited version, byte for byte.
    body: String,
    invited_email: String,
    motion_identity: MotionVersionIdentityDto,
}

pub(crate) async fn invite_motion_scene(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let req_id = request_id::current();
    if !valid_invite_token_shape(&token) {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    }
    let result: Result<Response, ApiError> = async {
        let Some((tenant, digest_hex)) = resolve_invite_tenant(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let Some((prism_id, version, email)) = invite_scope(tx.conn(), tenant, &digest_hex).await?
        else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        // Prism titles are mutable and not versioned, so the invite exposes a neutral,
        // version-safe title rather than the current workspace title.
        let row: Option<(String, String)> = sqlx::query_as(
            "SELECT p.kind, v.body_content \
             FROM prisms p \
             JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
               AND v.version = $3 \
             WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((kind, body)) = row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if kind != "motion" {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let motion_identity =
            super::motion_version_identity::version_identity(tx.conn(), tenant, prism_id, version)
                .await?
                .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        tx.commit().await.map_err(|_| internal())?;
        let mut response = Json(InviteMotionDto {
            title: "Motion review".to_owned(),
            version,
            body,
            invited_email: email,
            motion_identity,
        })
        .into_response();
        let headers = response.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        );
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
