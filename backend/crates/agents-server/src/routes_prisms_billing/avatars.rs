//! Avatar uploads for the caller's own profile photo and for agents, plus authenticated
//! streaming of the stored image bytes (`/v1/avatars/{avatarId}`).
//!
//! The server decides the image type from magic bytes alone; the client only supplies base64.
//! Every upload mints a fresh avatar id, so a published URL never changes content: replacing a
//! photo deletes the old row and inserts a new one, and the replaced object is deleted only
//! after the transaction commits (a row must never point at a deleted object).

use std::collections::HashMap;

use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode, FieldError};
use axum::Json;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::agents_mcp::{AGENT_COLUMNS, AgentRow, agent_dto};
use super::dto::AgentDto;
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};
use crate::routes_me::{MeProfileDto, load_profile};
use crate::routes_workspace::common::ApiResult;

const MAX_AVATAR_BYTES: usize = 512 * 1024;
const MAX_DIMENSION_PX: u32 = 1024;
/// Base64 of a 512 KiB image is ~699 KiB; this leaves room for the JSON envelope only.
const UPLOAD_BODY_LIMIT: usize = 720 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadAvatarRequest {
    pub data_base64: String,
}

pub(super) fn avatar_url(avatar_id: Uuid) -> String {
    format!("/v1/avatars/{avatar_id}")
}

fn invalid_avatar(code: &'static str, message: &'static str) -> ApiError {
    ApiError::invalid(vec![FieldError::new("/dataBase64", code, message)])
}

fn be32(bytes: &[u8], offset: usize) -> Option<u32> {
    let raw = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([
        raw.first().copied()?,
        raw.get(1).copied()?,
        raw.get(2).copied()?,
        raw.get(3).copied()?,
    ]))
}

fn le16(bytes: &[u8], offset: usize) -> Option<u16> {
    let raw = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([
        raw.first().copied()?,
        raw.get(1).copied()?,
    ]))
}

fn le24(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(
        u32::from(*bytes.get(offset)?)
            | (u32::from(*bytes.get(offset.checked_add(1)?)?) << 8)
            | (u32::from(*bytes.get(offset.checked_add(2)?)?) << 16),
    )
}

/// Sniffs `(mime_type, width, height)` from the image header only — no decoding, so a
/// multi-megabyte claim hidden in a header is rejected from the first bytes. Returns `None`
/// for anything that is not a well-formed PNG, JPEG or WebP header (SVG/GIF included).
fn sniff_image(bytes: &[u8]) -> Option<(&'static str, u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        // IHDR is the first chunk: length(4) type(4) width(4) height(4) at offset 8.
        if bytes.get(12..16) != Some(b"IHDR".as_slice()) {
            return None;
        }
        return Some(("image/png", be32(bytes, 16)?, be32(bytes, 20)?));
    }
    if bytes.starts_with(b"\xff\xd8") {
        return sniff_jpeg(bytes).map(|(w, h)| ("image/jpeg", w, h));
    }
    if bytes.len() >= 12
        && bytes.get(..4) == Some(b"RIFF".as_slice())
        && bytes.get(8..12) == Some(b"WEBP".as_slice())
    {
        return sniff_webp(bytes).map(|(w, h)| ("image/webp", w, h));
    }
    None
}

fn sniff_jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut offset = 2usize;
    loop {
        // Each marker is introduced by 0xFF; padding 0xFF bytes may repeat before the marker.
        if *bytes.get(offset)? != 0xff {
            return None;
        }
        let mut marker_offset = offset.checked_add(1)?;
        while bytes.get(marker_offset) == Some(&0xff) {
            marker_offset = marker_offset.checked_add(1)?;
        }
        let marker = *bytes.get(marker_offset)?;
        offset = marker_offset.checked_add(1)?;
        match marker {
            // Standalone markers carry no length payload.
            0xd8 | 0x01 | 0xd0..=0xd7 => {}
            0xd9 => return None,
            0xda => return None, // Scan data before any SOF: no dimensions exist.
            _ => {
                let len_raw = bytes.get(offset..offset.checked_add(2)?)?;
                let segment_len = usize::from(u16::from_be_bytes([
                    len_raw.first().copied()?,
                    len_raw.get(1).copied()?,
                ]));
                if segment_len < 2 {
                    return None;
                }
                let is_sof = matches!(
                    marker,
                    0xc0 | 0xc1
                        | 0xc2
                        | 0xc3
                        | 0xc5
                        | 0xc6
                        | 0xc7
                        | 0xc9
                        | 0xca
                        | 0xcb
                        | 0xcd
                        | 0xce
                        | 0xcf
                );
                if is_sof {
                    // Payload: precision(1) height(2) width(2).
                    let height = u16::from_be_bytes([
                        *bytes.get(offset.checked_add(3)?)?,
                        *bytes.get(offset.checked_add(4)?)?,
                    ]);
                    let width = u16::from_be_bytes([
                        *bytes.get(offset.checked_add(5)?)?,
                        *bytes.get(offset.checked_add(6)?)?,
                    ]);
                    return Some((u32::from(width), u32::from(height)));
                }
                offset = offset.checked_add(segment_len)?;
            }
        }
    }
}

fn sniff_webp(bytes: &[u8]) -> Option<(u32, u32)> {
    let fourcc = bytes.get(12..16)?;
    match fourcc {
        b"VP8X" => {
            // Payload: flags(1) reserved(3) canvas width-1(3 LE) canvas height-1(3 LE).
            let width = le24(bytes, 24)?.checked_add(1)?;
            let height = le24(bytes, 27)?.checked_add(1)?;
            Some((width, height))
        }
        b"VP8 " => {
            // Lossy keyframe: frame tag(3) magic(3) width(2 LE, 14 bits) height(2 LE, 14 bits).
            if bytes.get(23..26) != Some(b"\x9d\x01\x2a".as_slice()) {
                return None;
            }
            let width = u32::from(le16(bytes, 26)? & 0x3fff);
            let height = u32::from(le16(bytes, 28)? & 0x3fff);
            Some((width, height))
        }
        b"VP8L" => {
            if *bytes.get(20)? != 0x2f {
                return None;
            }
            let packed = bytes.get(21..25)?;
            let value = u32::from_le_bytes([
                packed.first().copied()?,
                packed.get(1).copied()?,
                packed.get(2).copied()?,
                packed.get(3).copied()?,
            ]);
            Some(((value & 0x3fff) + 1, ((value >> 14) & 0x3fff) + 1))
        }
        _ => None,
    }
}

fn decode_and_validate(data_base64: &str) -> Result<(Vec<u8>, &'static str), ApiError> {
    let bytes = STANDARD
        .decode(data_base64.trim())
        .map_err(|_| invalid_avatar("invalid_base64", "dataBase64 must be valid base64."))?;
    if bytes.is_empty() {
        return Err(invalid_avatar(
            "invalid_image",
            "dataBase64 must not be empty.",
        ));
    }
    if bytes.len() > MAX_AVATAR_BYTES {
        return Err(invalid_avatar(
            "too_large",
            "Image must be at most 512 KiB decoded.",
        ));
    }
    let Some((mime, width, height)) = sniff_image(&bytes) else {
        return Err(invalid_avatar(
            "invalid_image",
            "Only PNG, JPEG and WebP images are accepted.",
        ));
    };
    if width == 0 || height == 0 || width > MAX_DIMENSION_PX || height > MAX_DIMENSION_PX {
        return Err(invalid_avatar(
            "invalid_dimensions",
            "Image width and height must be between 1 and 1024 pixels.",
        ));
    }
    Ok((bytes, mime))
}

fn object_key(tenant_id: Uuid, avatar_id: Uuid) -> String {
    format!("tenants/{tenant_id}/avatars/{avatar_id}")
}

pub(super) async fn agent_avatar_url(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    agent_id: Uuid,
) -> Result<Option<String>, ApiError> {
    let row: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM avatar_images WHERE tenant_id = $1 AND agent_id = $2")
            .bind(tenant_id)
            .bind(agent_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(row.map(avatar_url))
}

/// Page-wide avatar lookup for agent lists: one query for every agent on the page.
pub(super) async fn agent_avatar_urls(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    agent_ids: &[Uuid],
) -> Result<HashMap<Uuid, String>, ApiError> {
    if agent_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT agent_id, id FROM avatar_images \
         WHERE tenant_id = $1 AND agent_id = ANY($2)",
    )
    .bind(tenant_id)
    .bind(agent_ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(rows
        .into_iter()
        .map(|(agent_id, avatar_id)| (agent_id, avatar_url(avatar_id)))
        .collect())
}

/// Serializes concurrent photo writes for one membership: the membership row lock is held
/// until commit, so two uploads for the same user can never interleave delete/insert. It also
/// re-checks that the caller is still active: offboarding can finish while an object uploads,
/// and it leaves role assignments and grants behind.
async fn lock_membership(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    user_id: Uuid,
) -> Result<(), ApiError> {
    let locked: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM tenant_memberships \
         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active' FOR NO KEY UPDATE",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    match locked {
        Some(_) => Ok(()),
        None => Err(ApiError::new(ErrorCode::NotFound)),
    }
}

/// The checks of `update_agent`, but with both row locks taken first: a check made before waiting
/// for a lock could pass on access that was revoked during the wait. Denials are 404 so existence
/// never leaks. View is checked too because the response carries the whole agent.
async fn lock_agent_for_edit(
    tx: &mut TenantTx<'_>,
    user_id: agents_kernel::UserId,
    agent_id: Uuid,
) -> Result<AgentRow, ApiError> {
    let tenant_id = tx.tenant_id().as_uuid();
    lock_membership(tx, tenant_id, user_id.as_uuid()).await?;
    // Before the lookup so a switched-off page answers alike for real and unknown ids; again after
    // the lock because the page can be switched off during the wait.
    require_member_feature(tx, user_id, WorkspaceFeature::Agents).await?;
    let row: AgentRow = sqlx::query_as(&format!(
        "SELECT {AGENT_COLUMNS} FROM agents \
         WHERE id = $1 AND deleted_at IS NULL FOR UPDATE",
    ))
    .bind(agent_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?
    .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    require_member_feature(tx, user_id, WorkspaceFeature::Agents).await?;
    for (action, level) in [("view", AccessLevel::View), ("edit", AccessLevel::Edit)] {
        let req = resource_request(user_id, "agents", "agent", agent_id, action, level);
        authorize(tx, &req, ErrorCode::NotFound).await?;
    }
    Ok(row)
}

/// One subject of an avatar row: exactly one side is set (enforced again by the CHECK).
struct AvatarSubject {
    user_id: Option<Uuid>,
    agent_id: Option<Uuid>,
}

/// A freshly stored upload, before its row exists.
struct UploadedAvatar<'a> {
    avatar_id: Uuid,
    mime_type: &'a str,
    byte_size: i64,
    object_key: &'a str,
}

/// Deletes the subject's current row (if any) and inserts the new one; returns the replaced
/// object key so the caller can delete that object only after commit.
async fn replace_avatar_row(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    subject: &AvatarSubject,
    uploaded: &UploadedAvatar<'_>,
) -> Result<Option<String>, ApiError> {
    let replaced: Option<String> = sqlx::query_scalar(
        "DELETE FROM avatar_images \
         WHERE tenant_id = $1 \
           AND (($2::uuid IS NOT NULL AND user_id = $2) \
             OR ($3::uuid IS NOT NULL AND agent_id = $3)) \
         RETURNING object_key",
    )
    .bind(tenant_id)
    .bind(subject.user_id)
    .bind(subject.agent_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    sqlx::query(
        "INSERT INTO avatar_images \
           (id, tenant_id, user_id, agent_id, mime_type, byte_size, object_key) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(uploaded.avatar_id)
    .bind(tenant_id)
    .bind(subject.user_id)
    .bind(subject.agent_id)
    .bind(uploaded.mime_type)
    .bind(uploaded.byte_size)
    .bind(uploaded.object_key)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(replaced)
}

async fn delete_avatar_row(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    user_id: Option<Uuid>,
    agent_id: Option<Uuid>,
) -> Result<Option<String>, ApiError> {
    let replaced: Option<String> = sqlx::query_scalar(
        "DELETE FROM avatar_images \
         WHERE tenant_id = $1 \
           AND (($2::uuid IS NOT NULL AND user_id = $2) \
             OR ($3::uuid IS NOT NULL AND agent_id = $3)) \
         RETURNING object_key",
    )
    .bind(tenant_id)
    .bind(user_id)
    .bind(agent_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(replaced)
}

/// Stores the object with no transaction open: a slow store must not hold a row lock or a pooled
/// connection. A failed put may still have landed, so its key is cleared too.
async fn put_object(
    state: &AppState,
    key: &str,
    bytes: &[u8],
    mime_type: &str,
) -> Result<(), ApiError> {
    if let Err(err) = state.storage.put(key, bytes, mime_type).await {
        let _ = state.storage.delete(key).await;
        return Err(err);
    }
    Ok(())
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(put_me_avatar))
        .routes(routes!(put_agent_avatar))
        .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT))
        .routes(routes!(delete_me_avatar))
        .routes(routes!(delete_agent_avatar))
        .routes(routes!(get_avatar))
}

#[utoipa::path(
    put,
    path = "/v1/me/avatar",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UploadAvatarRequest,
    responses(
        (status = 200, description = "Updated caller profile with the new avatar", body = MeProfileDto),
        (status = 400, description = "Invalid base64, unsupported or oversized image"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Caller is no longer an active member"),
        (status = 413, description = "Request body over the upload limit")
    )
)]
async fn put_me_avatar(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UploadAvatarRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (bytes, mime) = decode_and_validate(&body.data_base64)?;
        let tenant_id = principal.tenant_id.as_uuid();
        let user_id = principal.user_id.as_uuid();
        let avatar_id = Uuid::now_v7();
        let key = object_key(tenant_id, avatar_id);
        let byte_size = i64::try_from(bytes.len()).unwrap_or(0);

        put_object(&state, &key, &bytes, mime).await?;
        let uploaded = UploadedAvatar {
            avatar_id,
            mime_type: mime,
            byte_size,
            object_key: &key,
        };
        let stored = async {
            let mut tx = tenant_tx(&state, &principal).await?;
            lock_membership(&mut tx, tenant_id, user_id).await?;
            let subject = AvatarSubject {
                user_id: Some(user_id),
                agent_id: None,
            };
            let replaced = replace_avatar_row(&mut tx, tenant_id, &subject, &uploaded).await?;
            let profile = load_profile(&mut tx, principal.user_id, principal.tenant_id).await?;
            Ok::<_, ApiError>((tx, replaced, profile))
        }
        .await;
        let (tx, replaced, profile) = match stored {
            Ok(stored) => stored,
            Err(err) => {
                let _ = state.storage.delete(&key).await;
                return Err(err);
            }
        };
        // A failed commit may still have gone through, so the new object stays: an orphan is
        // harmless, a row without its object is a broken photo.
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if let Some(old_key) = replaced {
            let _ = state.storage.delete(&old_key).await;
        }
        Ok(Json(profile).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/me/avatar",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller profile without an avatar", body = MeProfileDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Caller profile not found")
    )
)]
async fn delete_me_avatar(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant_id = principal.tenant_id.as_uuid();
        let user_id = principal.user_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        lock_membership(&mut tx, tenant_id, user_id).await?;
        let replaced = delete_avatar_row(&mut tx, tenant_id, Some(user_id), None).await?;
        let profile = load_profile(&mut tx, principal.user_id, principal.tenant_id).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if let Some(old_key) = replaced {
            let _ = state.storage.delete(&old_key).await;
        }
        Ok(Json(profile).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    put,
    path = "/v1/agents/{id}/avatar",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    request_body = UploadAvatarRequest,
    responses(
        (status = 200, description = "Updated agent with the new avatar", body = AgentDto),
        (status = 400, description = "Invalid base64, unsupported or oversized image"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "The Agents page is off for members"),
        (status = 404, description = "Agent not found or not editable by the caller"),
        (status = 413, description = "Request body over the upload limit")
    )
)]
async fn put_agent_avatar(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UploadAvatarRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (bytes, mime) = decode_and_validate(&body.data_base64)?;
        let tenant_id = principal.tenant_id.as_uuid();
        let avatar_id = Uuid::now_v7();
        let key = object_key(tenant_id, avatar_id);
        let byte_size = i64::try_from(bytes.len()).unwrap_or(0);

        // Checked before the store so a caller without edit access cannot write objects, and again
        // below under the row lock because access can change while the object uploads.
        let mut tx = tenant_tx(&state, &principal).await?;
        lock_agent_for_edit(&mut tx, principal.user_id, id).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        put_object(&state, &key, &bytes, mime).await?;
        let uploaded = UploadedAvatar {
            avatar_id,
            mime_type: mime,
            byte_size,
            object_key: &key,
        };
        // An agent photo applies at once and is not part of the draft: this path never touches
        // `draft_revision`, `version`, `has_unpublished_changes` or `agent_versions`.
        let stored = async {
            let mut tx = tenant_tx(&state, &principal).await?;
            let row = lock_agent_for_edit(&mut tx, principal.user_id, id).await?;
            let subject = AvatarSubject {
                user_id: None,
                agent_id: Some(id),
            };
            let replaced = replace_avatar_row(&mut tx, tenant_id, &subject, &uploaded).await?;
            Ok::<_, ApiError>((tx, replaced, row))
        }
        .await;
        let (tx, replaced, row) = match stored {
            Ok(stored) => stored,
            Err(err) => {
                let _ = state.storage.delete(&key).await;
                return Err(err);
            }
        };
        // See `put_me_avatar`: the object survives a commit whose outcome is unknown.
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if let Some(old_key) = replaced {
            let _ = state.storage.delete(&old_key).await;
        }
        Ok(Json(agent_dto(
            row,
            tenant_id,
            principal.user_id.as_uuid(),
            Some(avatar_url(avatar_id)),
        ))
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/agents/{id}/avatar",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Updated agent without an avatar", body = AgentDto),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "The Agents page is off for members"),
        (status = 404, description = "Agent not found or not editable by the caller")
    )
)]
async fn delete_agent_avatar(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant_id = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        let row = lock_agent_for_edit(&mut tx, principal.user_id, id).await?;
        let replaced = delete_avatar_row(&mut tx, tenant_id, None, Some(id)).await?;
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if let Some(old_key) = replaced {
            let _ = state.storage.delete(&old_key).await;
        }
        Ok(Json(agent_dto(row, tenant_id, principal.user_id.as_uuid(), None)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/avatars/{avatarId}",
    tag = "avatars",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("avatarId" = Uuid, Path, description = "Avatar UUID v7")),
    responses(
        (status = 200, description = "Avatar image bytes"),
        (status = 304, description = "The caller's cached copy is current and still readable"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Avatar not found or not readable by the caller")
    )
)]
async fn get_avatar(
    State(state): State<AppState>,
    Path(avatar_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant_id = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        let row: Option<(Option<Uuid>, Option<Uuid>, String, String)> = sqlx::query_as(
            "SELECT user_id, agent_id, mime_type, object_key \
             FROM avatar_images WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(avatar_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let Some((user_id, agent_id, mime_type, object_key)) = row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if user_id.is_some() {
            // A profile photo is readable by any active member of the same workspace.
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
                 WHERE tenant_id = $1 AND user_id = $2 AND status = 'active')",
            )
            .bind(tenant_id)
            .bind(principal.user_id.as_uuid())
            .fetch_one(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            if !active {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
        }
        if let Some(agent_id) = agent_id {
            // Same gate as `get_agent`: the agent must exist undeleted and pass `agent.view`.
            let agent_alive: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM agents \
                 WHERE id = $1 AND deleted_at IS NULL)",
            )
            .bind(agent_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            if !agent_alive {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
            authorize(
                &mut tx,
                &AuthzRequest {
                    user_id: principal.user_id,
                    feature_key: "agents".to_owned(),
                    permission: "agent.view".to_owned(),
                    resource_kind: "agent".to_owned(),
                    resource_id: agent_id,
                    required_level: AccessLevel::View,
                    target_org_unit_id: None,
                },
                ErrorCode::NotFound,
            )
            .await?;
        }
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        // `no-cache` makes the browser ask every time, so a cached photo stops showing once access
        // is revoked. The id names the content, so a matching tag needs no read from the store.
        let etag = format!("\"{avatar_id}\"");
        let cached = headers
            .get_all(header::IF_NONE_MATCH)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .any(|value| value.trim() == "*" || value.contains(&etag));
        let mut response = if cached {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            let bytes = state
                .storage
                .get(&object_key)
                .await
                .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
            Response::new(Body::from(bytes))
        };
        let headers = response.headers_mut();
        if let Ok(etag) = HeaderValue::from_str(&etag) {
            headers.insert(header::ETAG, etag);
        }
        if let Ok(mime) = HeaderValue::from_str(&mime_type) {
            headers.insert(header::CONTENT_TYPE, mime);
        }
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("inline"),
        );
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
        Ok(response)
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[cfg(test)]
mod tests {
    use super::sniff_image;

    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02,
    ];

    #[test]
    fn sniff_reads_png_dimensions_and_rejects_truncation() {
        assert_eq!(sniff_image(PNG_1X1), Some(("image/png", 1, 1)));
        assert_eq!(sniff_image(PNG_1X1.get(..20).unwrap_or(&[])), None);
        assert_eq!(
            sniff_image(b"<svg xmlns='http://www.w3.org/2000/svg'/>"),
            None
        );
        assert_eq!(sniff_image(b"GIF89a"), None);
    }

    #[test]
    fn sniff_reads_jpeg_sof_dimensions() {
        // SOI, APP0 segment, then SOF0 with height 48, width 64.
        let jpeg: &[u8] = &[
            0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, 0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00,
            0x30, 0x00, 0x40,
        ];
        assert_eq!(sniff_image(jpeg), Some(("image/jpeg", 64, 48)));
        assert_eq!(sniff_image(jpeg.get(..8).unwrap_or(&[])), None);
    }

    #[test]
    fn sniff_reads_webp_dimensions() {
        // VP8X: canvas 100x50 stored minus one.
        let mut vp8x = Vec::new();
        vp8x.extend_from_slice(b"RIFF");
        vp8x.extend_from_slice(&[0u8; 4]);
        vp8x.extend_from_slice(b"WEBPVP8X");
        vp8x.extend_from_slice(&[10, 0, 0, 0]);
        vp8x.extend_from_slice(&[0, 0, 0, 0]);
        vp8x.extend_from_slice(&[99, 0, 0, 50 - 1, 0, 0]);
        assert_eq!(sniff_image(&vp8x), Some(("image/webp", 100, 50)));

        // VP8L: packed 14-bit (width-1, height-1) = (1,2) -> 2x3.
        let mut vp8l = Vec::new();
        vp8l.extend_from_slice(b"RIFF");
        vp8l.extend_from_slice(&[0u8; 4]);
        vp8l.extend_from_slice(b"WEBPVP8L");
        vp8l.extend_from_slice(&[5, 0, 0, 0, 0x2f]);
        let packed: u32 = 1 | (2 << 14);
        vp8l.extend_from_slice(&packed.to_le_bytes());
        assert_eq!(sniff_image(&vp8l), Some(("image/webp", 2, 3)));
    }
}
