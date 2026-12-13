//! S3-backed chat attachment upload, authenticated content streaming, and deletion.

use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::types::Json as Jsonb;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{ApiResult, INCOGNITO_TTL, internal};
use super::file_extract::{AttachmentKind, ExtractedFile, MAX_FILE_BYTES, Pages, Unreadable};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, discard_object, put_object, tenant_tx};
use crate::storage::sha256_hex;

/// 24 MiB JSON body limit accommodates a 15 MiB binary encoded in base64 (~20 MiB).
const UPLOAD_BODY_LIMIT: usize = 24 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadFileRequest {
    pub filename: String,
    #[serde(default)]
    pub mime_type: Option<String>,
    pub data_base64: String,
    #[serde(default)]
    pub is_incognito: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatAttachmentDto {
    pub id: Uuid,
    pub filename: String,
    pub mime_type: String,
    /// One of `image`, `pdf`, `document`, `text`.
    pub kind: String,
    pub byte_size: i64,
    pub page_count: i32,
    /// Number of scanned/image PDF pages rendered for Vision models.
    #[serde(default)]
    pub visual_page_count: i32,
    pub content_url: String,
    pub created_at: String,
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(upload_file))
        .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT))
        .routes(routes!(get_file_content))
        .routes(routes!(delete_file))
}

fn safe_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("file").trim();
    let cleaned: String = base.chars().filter(|c| !c.is_control()).take(180).collect();
    if cleaned.is_empty() {
        "file".to_owned()
    } else {
        cleaned
    }
}

fn key_slug(raw: &str) -> String {
    let slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    // The local store keeps keys as paths, where a file called `pages` and the directory of the page
    // images cannot both exist.
    if matches!(slug.as_str(), "" | "." | ".." | "pages") {
        "file.bin".to_owned()
    } else {
        slug
    }
}

fn original_key(tenant: Uuid, id: Uuid, filename: &str) -> String {
    format!("tenants/{tenant}/files/{id}/{}", key_slug(filename))
}

/// Page images have a directory of their own: a slug never contains a slash, so no file name can
/// produce one of these keys.
fn page_key(tenant: Uuid, id: Uuid, page: u32) -> String {
    format!("tenants/{tenant}/files/{id}/pages/{page}.jpg")
}

/// Why a model could see nothing of this file, or `None`. A picture is enough without text, and an
/// empty document is only empty.
fn unusable(file: &ExtractedFile) -> Option<Unreadable> {
    match (file.kind, &file.text) {
        _ if !file.visual_pages.is_empty() => None,
        // A page without text is drawn, so no picture means that drawing failed.
        (AttachmentKind::Pdf, Err(_)) | (_, Err(Unreadable::Failed)) => Some(Unreadable::Failed),
        _ => None,
    }
}

#[utoipa::path(
    post,
    path = "/v1/files",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = UploadFileRequest,
    responses(
        (status = 201, description = "Uploaded and extracted chat attachment stored in S3", body = ChatAttachmentDto),
        (status = 400, description = "Unsupported file type, invalid base64, file too large, or a file that could not be read"),
        (status = 401, description = "Authentication required")
    )
)]
async fn upload_file(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UploadFileRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let filename = safe_filename(&body.filename);
        let raw = STANDARD
            .decode(body.data_base64.trim())
            .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
        if raw.is_empty() || raw.len() > MAX_FILE_BYTES {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let raw = Bytes::from(raw);
        let extracted = state
            .file_extractor
            .extract(&filename, &raw, Pages::Visual)
            .await
            .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
        if let Some(reason) = unusable(&extracted) {
            return Err(reason.refusal());
        }

        let id = Uuid::now_v7();
        let tenant = principal.tenant_id.as_uuid();
        let sha = sha256_hex(&raw);
        let object_key = original_key(tenant, id, &filename);
        let visual_keys: Vec<String> = extracted
            .visual_pages
            .iter()
            .map(|(page, _)| page_key(tenant, id, *page))
            .collect();
        let is_incognito = body.is_incognito.unwrap_or(false);
        let expires_at = is_incognito.then(|| Utc::now() + chrono::TimeDelta::hours(INCOGNITO_TTL));
        let byte_size = i64::try_from(raw.len()).unwrap_or(0);
        let visual_page_count = i32::try_from(visual_keys.len()).unwrap_or(0);

        let mut put_keys = Vec::with_capacity(visual_keys.len() + 1);
        let stored = async {
            put_object(&state, &principal, &object_key, &raw, &extracted.mime_type).await?;
            put_keys.push(&object_key);
            for (key, (_, jpeg)) in visual_keys.iter().zip(&extracted.visual_pages) {
                put_object(&state, &principal, key, jpeg, "image/jpeg").await?;
                put_keys.push(key);
            }
            let mut tx = tenant_tx(&state, &principal).await?;
            let created_at: DateTime<Utc> = sqlx::query_scalar(
                "INSERT INTO chat_attachments \
                   (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, \
                    object_key, extracted_text, page_count, visual_page_keys, is_incognito, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14) \
                 RETURNING created_at",
            )
            .bind(id)
            .bind(tenant)
            .bind(principal.user_id.as_uuid())
            .bind(&filename)
            .bind(&extracted.mime_type)
            .bind(extracted.kind.as_str())
            .bind(byte_size)
            .bind(&sha)
            .bind(&object_key)
            .bind(extracted.text.as_deref().unwrap_or_default())
            .bind(extracted.page_count)
            .bind(Jsonb(&visual_keys))
            .bind(is_incognito)
            .bind(expires_at)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            Ok::<_, ApiError>((tx, created_at))
        }
        .await;
        let (tx, created_at) = match stored {
            Ok(stored) => stored,
            Err(err) => {
                for key in put_keys {
                    discard_object(&state, &principal, key).await;
                }
                return Err(err);
            }
        };
        // A failed commit may still have gone through, so the objects stay.
        tx.commit().await.map_err(|_| internal())?;

        Ok((
            StatusCode::CREATED,
            Json(ChatAttachmentDto {
                id,
                filename,
                mime_type: extracted.mime_type,
                kind: extracted.kind.as_str().to_owned(),
                byte_size,
                page_count: extracted.page_count,
                visual_page_count,
                content_url: format!("/v1/files/{id}/content"),
                created_at: format_iso_utc(created_at),
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/files/{id}/content",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Uploaded file UUID")),
    responses(
        (status = 200, description = "Original uploaded file bytes from S3"),
        (status = 404, description = "File not found or expired")
    )
)]
async fn get_file_content(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT filename, mime_type, object_key FROM chat_attachments \
             WHERE id = $1 AND user_id = $2 AND (expires_at IS NULL OR expires_at > now())",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let Some((filename, mime_type, object_key)) = row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let bytes = state.storage.get(&object_key).await?;
        let mut resp = Response::new(axum::body::Body::from(bytes));
        let h = resp.headers_mut();
        if let Ok(ct) = HeaderValue::from_str(&mime_type) {
            h.insert(header::CONTENT_TYPE, ct);
        }
        let disp = format!("inline; filename=\"{}\"", filename.replace('"', "_"));
        if let Ok(cd) = HeaderValue::from_str(&disp) {
            h.insert(header::CONTENT_DISPOSITION, cd);
        }
        h.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
        Ok(resp)
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/files/{id}",
    tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Uploaded file UUID")),
    responses(
        (status = 204, description = "File removed from metadata and S3"),
        (status = 404, description = "File not found")
    )
)]
async fn delete_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let row: Option<(String, Jsonb<Vec<String>>)> = sqlx::query_as(
            "DELETE FROM chat_attachments WHERE id = $1 AND user_id = $2 \
             RETURNING object_key, visual_page_keys",
        )
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let Some((object_key, visual_keys)) = row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        // For speed only: the row's trigger has queued every key, so a failure here loses nothing.
        let _ = state.storage.delete(&object_key).await;
        for key in visual_keys.0 {
            let _ = state.storage.delete(&key).await;
        }
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_file_name_reaches_the_page_images() {
        let (tenant, id) = (Uuid::now_v7(), Uuid::now_v7());
        let pages = format!("tenants/{tenant}/files/{id}/pages");
        for name in [
            "page-1.jpg",
            "1.jpg",
            "pages",
            "pages/1.jpg",
            "pages\\1.jpg",
            "/pages/1.jpg",
            "../pages/1.jpg",
            "pages\u{2215}1.jpg",
            "pages%2F1.jpg",
            "",
            "..",
        ] {
            // With and without `safe_filename` in front: the key alone must hold.
            for name in [name.to_owned(), safe_filename(name)] {
                assert!(!key_slug(&name).contains('/'), "{name}");
                let key = original_key(tenant, id, &name);
                assert!(
                    key != pages && !key.starts_with(&format!("{pages}/")),
                    "{key}"
                );
            }
        }
        assert_eq!(page_key(tenant, id, 1), format!("{pages}/1.jpg"));
    }
}
