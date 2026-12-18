//! Reusable Project Context: uploaded files (PDF/DOCX/TXT/code/images), pasted text snippets,
//! and linked workspace Knowledge Bases.

use std::collections::HashMap;

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kb::KbScope;
use agents_kernel::{ApiError, ErrorCode, FieldError, UserId, format_iso_utc};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::common::{ApiResult, internal};
use super::file_extract::{AttachmentKind, Pages, Unreadable};
use super::project_access::require_project_access;
use super::project_dto::{
    CreateProjectTextRequest, LinkProjectKbRequest, PROJECT_CAPACITY_TOKENS, ProjectFileDto,
    ProjectFilesResponse, ProjectKbDto, ProjectKbsResponse, UploadProjectFileRequest,
    compute_capacity_percent,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::kb_grants::require_kb_access;
use crate::routes_kb_mcp::retrieval::visible_kbs_in_scope;
use crate::routes_prisms_billing::shared::{authenticate, discard_object, put_object, tenant_tx};

/// What the upload dialog promises (`MAX_PROJECT_FILE_BYTES`).
const MAX_PROJECT_FILE_BYTES: usize = 10 * 1024 * 1024;
/// 10 MiB is 13.3 MiB in base64; the rest is for the file name and the JSON around it.
const UPLOAD_BODY_LIMIT: usize = 14 * 1024 * 1024;
const MAX_TEXT_SNIPPET_BYTES: usize = 512 * 1024;
const PREVIEW_CHARS: usize = 240;

type ProjectFileRow = (
    Uuid,
    Uuid,
    String,
    String,
    String,
    i64,
    i32,
    String,
    String,
    DateTime<Utc>,
);

fn safe_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("document").trim();
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && *c != '"' && *c != '\'')
        .take(160)
        .collect();
    if cleaned.is_empty() {
        "document.txt".to_owned()
    } else {
        cleaned
    }
}

fn key_slug(filename: &str) -> String {
    let s: String = filename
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
    if s.is_empty() { "file".to_owned() } else { s }
}

fn estimate_tokens(text: &str) -> i32 {
    let chars = text.chars().count();
    if chars == 0 {
        return 0;
    }
    i32::try_from(chars.div_ceil(4)).unwrap_or(i32::MAX)
}

fn row_to_file_dto(r: ProjectFileRow) -> ProjectFileDto {
    let preview = (!r.8.trim().is_empty()).then(|| r.8.chars().take(PREVIEW_CHARS).collect());
    ProjectFileDto {
        id: r.0,
        project_id: r.1,
        filename: r.2,
        content_type: r.3,
        source_kind: r.4,
        size_bytes: r.5,
        token_estimate: r.6,
        status: r.7,
        preview_text: preview,
        content_url: format!("/v1/projects/{}/files/{}/content", r.1, r.0),
        created_at: format_iso_utc(r.9),
    }
}

#[utoipa::path(
    get, path = "/v1/projects/{id}/files", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ProjectFilesResponse), (status = 401), (status = 404))
)]
async fn list_project_files(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let rows: Vec<ProjectFileRow> = sqlx::query_as(
            "SELECT id, project_id, filename, content_type, source_kind, size_bytes, \
                    token_estimate, status, extracted_text, created_at \
             FROM project_files \
             WHERE tenant_id = $1 AND project_id = $2 \
             ORDER BY created_at DESC LIMIT 200",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let total_tokens: i64 = rows.iter().map(|r| i64::from(r.6)).sum();
        Ok(Json(ProjectFilesResponse {
            data: rows.into_iter().map(row_to_file_dto).collect(),
            total_tokens,
            capacity_limit_tokens: PROJECT_CAPACITY_TOKENS,
            capacity_percent: compute_capacity_percent(total_tokens),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/projects/{id}/files", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UploadProjectFileRequest,
    responses(
        (status = 201, body = ProjectFileDto),
        (status = 400, description = "Invalid base64, unsupported type, over 10 MiB, or a file without readable text"),
        (status = 401),
        (status = 404),
        (status = 413, description = "Request body over the upload limit")
    )
)]
async fn upload_project_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UploadProjectFileRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        // Short authz check before heavy file extraction and S3 I/O.
        {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            tx.commit().await.map_err(|_| internal())?;
        }

        let filename = safe_filename(&body.filename);
        let raw = STANDARD
            .decode(body.data_base64.trim())
            .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
        if raw.is_empty() {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if raw.len() > MAX_PROJECT_FILE_BYTES {
            return Err(ApiError::invalid(vec![FieldError::new(
                "file",
                "too_large",
                "The file must be 10 MiB or smaller.",
            )]));
        }
        let raw = Bytes::from(raw);
        let extracted = state
            .file_extractor
            .extract(&filename, &raw, Pages::TextOnly)
            .await
            .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
        let is_image = extracted.kind == AttachmentKind::Image;
        let text = if is_image {
            agents_motion::image_normalize::inspect_image(&raw).map_err(|error| match error {
                agents_motion::image_normalize::NormalizeError::TooLarge => {
                    ApiError::new(ErrorCode::PayloadTooLarge)
                }
                agents_motion::image_normalize::NormalizeError::Animated => {
                    ApiError::new(ErrorCode::UnsupportedMediaType)
                        .message("Animated images are not supported.")
                }
                _ => ApiError::new(ErrorCode::UnsupportedMediaType)
                    .message("Only single-frame PNG, JPEG and WebP images are supported."),
            })?;
            String::new()
        } else {
            // A project gives the model text only, so a file without any would be silently useless.
            extracted.text.map_err(Unreadable::refusal)?
        };

        let file_id = Uuid::now_v7();
        let tenant = principal.tenant_id.as_uuid();
        let object_key = format!(
            "tenants/{tenant}/projects/{id}/files/{file_id}/{}",
            key_slug(&filename)
        );
        let sha256 = agents_storage::sha256_hex(&raw);
        put_object(&state, &principal, &object_key, &raw, &extracted.mime_type).await?;

        let size_bytes = i64::try_from(raw.len()).unwrap_or(0);
        let token_estimate = estimate_tokens(&text);

        let stored = async {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            let row: ProjectFileRow = sqlx::query_as(
                "INSERT INTO project_files \
                   (id, tenant_id, project_id, uploaded_by_user_id, filename, content_type, \
                    source_kind, size_bytes, object_key, extracted_text, token_estimate, status) \
                 VALUES ($1, $2, $3, $4, $5, $6, 'file', $7, $8, $9, $10, 'ready') \
                 RETURNING id, project_id, filename, content_type, source_kind, size_bytes, \
                           token_estimate, status, extracted_text, created_at",
            )
            .bind(file_id)
            .bind(tenant)
            .bind(id)
            .bind(principal.user_id.as_uuid())
            .bind(&filename)
            .bind(&extracted.mime_type)
            .bind(size_bytes)
            .bind(&object_key)
            .bind(&text)
            .bind(token_estimate)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            if is_image {
                crate::routes_assets::registration::register_project_file_asset(
                    &mut tx,
                    &principal,
                    id,
                    file_id,
                    &sha256,
                    &extracted.mime_type,
                    size_bytes,
                    &filename,
                    principal.user_id.as_uuid(),
                )
                .await?;
            }
            Ok::<_, ApiError>((tx, row))
        }
        .await;
        let (tx, row) = match stored {
            Ok(stored) => stored,
            Err(err) => {
                discard_object(&state, &principal, &object_key).await;
                return Err(err);
            }
        };
        // A failed commit may still have gone through, so the object stays.
        tx.commit().await.map_err(|_| internal())?;

        Ok((StatusCode::CREATED, Json(row_to_file_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/projects/{id}/texts", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = CreateProjectTextRequest,
    responses((status = 201, body = ProjectFileDto), (status = 400), (status = 401), (status = 404))
)]
async fn create_project_text(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<CreateProjectTextRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let title = safe_filename(body.title.trim());
        let content = body.content.trim();
        if content.is_empty() || content.len() > MAX_TEXT_SNIPPET_BYTES {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            tx.commit().await.map_err(|_| internal())?;
        }

        let file_id = Uuid::now_v7();
        let tenant = principal.tenant_id.as_uuid();
        let raw = content.as_bytes();
        let object_key = format!(
            "tenants/{tenant}/projects/{id}/texts/{file_id}/{}.txt",
            key_slug(&title)
        );
        state
            .storage
            .put(&object_key, raw, "text/plain; charset=utf-8")
            .await?;

        let size_bytes = i64::try_from(raw.len()).unwrap_or(0);
        let token_estimate = estimate_tokens(content);

        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let row: ProjectFileRow = sqlx::query_as(
            "INSERT INTO project_files \
               (id, tenant_id, project_id, uploaded_by_user_id, filename, content_type, \
                source_kind, size_bytes, object_key, extracted_text, token_estimate, status) \
             VALUES ($1, $2, $3, $4, $5, 'text/plain', 'text', $6, $7, $8, $9, 'ready') \
             RETURNING id, project_id, filename, content_type, source_kind, size_bytes, \
                       token_estimate, status, extracted_text, created_at",
        )
        .bind(file_id)
        .bind(tenant)
        .bind(id)
        .bind(principal.user_id.as_uuid())
        .bind(&title)
        .bind(size_bytes)
        .bind(&object_key)
        .bind(content)
        .bind(token_estimate)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok((StatusCode::CREATED, Json(row_to_file_dto(row))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/projects/{id}/files/{file_id}/content", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("file_id" = Uuid, Path)),
    responses((status = 200), (status = 401), (status = 404))
)]
async fn get_project_file_content(
    State(state): State<AppState>,
    Path((id, file_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let (filename, content_type, object_key): (String, String, String) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
            let row: Option<(String, String, String)> = sqlx::query_as(
                "SELECT filename, content_type, object_key FROM project_files \
                 WHERE tenant_id = $1 AND project_id = $2 AND id = $3",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(file_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            row.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
        };

        let bytes = state.storage.get(&object_key).await?;
        let mut resp = (StatusCode::OK, bytes).into_response();
        let hdrs = resp.headers_mut();
        if let Ok(v) = HeaderValue::from_str(&content_type) {
            hdrs.insert(header::CONTENT_TYPE, v);
        }
        hdrs.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        // A copy in the browser would outlive the reader's access to the project.
        hdrs.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        if let Ok(disp) = HeaderValue::from_str(&format!(
            "attachment; filename=\"{}\"",
            safe_filename(&filename)
        )) {
            hdrs.insert(header::CONTENT_DISPOSITION, disp);
        }
        Ok(resp)
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[derive(Debug, Clone, serde::Deserialize)]
struct DeleteProjectFileQuery {
    #[serde(default, alias = "pins", alias = "assetPins", alias = "pinAction")]
    asset_pins: Option<String>,
    #[serde(default, alias = "confirmToken", alias = "confirm_token")]
    confirm_token: Option<String>,
}

#[utoipa::path(
    delete, path = "/v1/projects/{id}/files/{file_id}", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path),
        ("file_id" = Uuid, Path),
        ("assetPins" = Option<String>, Query),
        ("confirmToken" = Option<String>, Query, description = "Token from the 409 approval_required impact response")
    ),
    responses(
        (status = 204),
        (status = 401),
        (status = 404),
        (status = 409, description = "Saved artifact pins exist; confirm with assetPins and confirmToken")
    )
)]
async fn delete_project_file(
    State(state): State<AppState>,
    Path((id, file_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<DeleteProjectFileQuery>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let raw_choice = query.asset_pins.as_deref().or_else(|| {
            headers
                .get("x-asset-pin-action")
                .and_then(|value| value.to_str().ok())
        });
        let choice = crate::routes_assets::access::parse_source_delete_choice(raw_choice)?;
        let confirm_token = query.confirm_token.as_deref().or_else(|| {
            headers
                .get("x-confirm-token")
                .and_then(|value| value.to_str().ok())
        });
        let object_key: String = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM project_files \
                 WHERE tenant_id = $1 AND project_id = $2 AND id = $3)",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(file_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            if !exists {
                return Err(ApiError::new(ErrorCode::NotFound));
            }
            let impact =
                crate::routes_assets::access::source_pin_impact(&mut tx, "project_file", file_id)
                    .await?;
            if impact.live_pins > 0 {
                let asset_id = impact.asset_id.unwrap_or(file_id);
                let revision = match impact.asset_id {
                    Some(asset_id) => crate::routes_assets::access::load_asset(&mut tx, asset_id)
                        .await?
                        .map_or(1, |asset| asset.source_revision),
                    None => 1,
                };
                let (audience_fingerprint, audience) =
                    crate::routes_assets::approval::project_audience(&mut tx, id).await?;
                let affected_count = i64::try_from(impact.prism_ids.len()).unwrap_or(i64::MAX);
                let facts = crate::routes_assets::approval::ConfirmFacts::from_principal(
                    &principal,
                    "project_file.delete_with_pins",
                    asset_id,
                    revision,
                    format!("project:{id}/file:{file_id}"),
                    audience_fingerprint,
                    vec![
                        ("affectedPrisms", affected_count),
                        ("livePins", impact.live_pins),
                    ],
                    impact.prism_ids.clone(),
                );
                let details = serde_json::json!({
                    "livePins": impact.live_pins,
                    "prismIds": impact.prism_ids,
                    "choices": ["keep", "revoke"],
                    "audience": audience,
                    "impact": {
                        "livePins": impact.live_pins,
                        "affectedPrisms": affected_count,
                    },
                    "affectedArtifacts": {
                        "count": affected_count,
                        "prisms": impact.prism_ids.iter().map(|prism_id| serde_json::json!({
                            "prismId": prism_id,
                        })).collect::<Vec<_>>(),
                    },
                });
                let now = chrono::Utc::now();
                if choice.is_none()
                    || !crate::routes_assets::approval::token_matches(
                        &state,
                        &facts,
                        confirm_token,
                        now,
                    )
                {
                    let _ = tx.rollback().await;
                    return Err(crate::routes_assets::approval::approval_required(
                        &state, &facts, details, now,
                    ));
                }
            }
            if let Some(asset_id) = impact.asset_id {
                if choice == Some(true) {
                    sqlx::query(
                        "DELETE FROM asset_bindings \
                         WHERE tenant_id = $1 AND asset_id = $2 AND scope_kind = 'project'",
                    )
                    .bind(principal.tenant_id.as_uuid())
                    .bind(asset_id)
                    .execute(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                } else {
                    crate::routes_assets::promotion::revoke_asset_tree(&mut tx, asset_id).await?;
                }
            }
            let deleted: Option<String> = sqlx::query_scalar(
                "DELETE FROM project_files \
                 WHERE tenant_id = $1 AND project_id = $2 AND id = $3 \
                 RETURNING object_key",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(id)
            .bind(file_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            deleted.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
        };
        // For speed only: the row's trigger has queued the key, so a failure here loses nothing.
        let _ = state.storage.delete(&object_key).await;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/projects/{id}/kbs", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = ProjectKbsResponse), (status = 401), (status = 404))
)]
async fn list_project_kbs(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let rows: Vec<(Uuid, String, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT kb.id, kb.name, kb.description, pkb.created_at \
             FROM project_knowledge_bases pkb \
             JOIN knowledge_base_refs kb ON kb.tenant_id = pkb.tenant_id AND kb.id = pkb.kb_id \
             WHERE pkb.tenant_id = $1 AND pkb.project_id = $2 \
             ORDER BY pkb.created_at DESC",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        // Seeing the project is not seeing its knowledge: each reader gets the bases they may view.
        let linked: Vec<Uuid> = rows.iter().map(|row| row.0).collect();
        let visible =
            visible_kbs_in_scope(&mut tx, principal.user_id, &KbScope::Only(linked)).await?;
        tx.commit().await.map_err(|_| internal())?;
        let data = rows
            .into_iter()
            .filter(|row| visible.contains(&row.0))
            .map(|(kb_id, name, description, linked_at)| ProjectKbDto {
                id: kb_id,
                name,
                description,
                linked_at: format_iso_utc(linked_at),
            })
            .collect();
        Ok(Json(ProjectKbsResponse { data }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/projects/{id}/kbs", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = LinkProjectKbRequest,
    responses((status = 201, body = ProjectKbDto), (status = 401), (status = 404))
)]
async fn link_project_kb(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<LinkProjectKbRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        require_kb_access(&mut tx, principal.user_id, body.kb_id, AccessLevel::View).await?;
        let kb: Option<(String, String)> = sqlx::query_as(
            "SELECT name, description FROM knowledge_base_refs WHERE id = $1",
        )
        .bind(body.kb_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((name, description)) = kb else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let linked_at: DateTime<Utc> = sqlx::query_scalar(
            "INSERT INTO project_knowledge_bases (tenant_id, project_id, kb_id, linked_by_user_id) \
             VALUES ($1, $2, $3, $4) \
             ON CONFLICT (tenant_id, project_id, kb_id) DO UPDATE SET linked_by_user_id = EXCLUDED.linked_by_user_id \
             RETURNING created_at",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(body.kb_id)
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

        Ok((
            StatusCode::CREATED,
            Json(ProjectKbDto {
                id: body.kb_id,
                name,
                description,
                linked_at: format_iso_utc(linked_at),
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    delete, path = "/v1/projects/{id}/kbs/{kb_id}", tag = "workspace",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("kb_id" = Uuid, Path)),
    responses((status = 204), (status = 401), (status = 404))
)]
async fn unlink_project_kb(
    State(state): State<AppState>,
    Path((id, kb_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_project_access(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let deleted = sqlx::query(
            "DELETE FROM project_knowledge_bases \
             WHERE tenant_id = $1 AND project_id = $2 AND kb_id = $3",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(kb_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        tx.commit().await.map_err(|_| internal())?;
        if deleted == 0 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// How many of each project's linked knowledge bases this person may view: the number
/// `GET /v1/projects/{id}/kbs` lists for them. A project without one has no entry.
pub(super) async fn visible_kb_counts(
    tx: &mut TenantTx<'_>,
    user: UserId,
    project_ids: &[Uuid],
) -> Result<HashMap<Uuid, i64>, ApiError> {
    let links: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT project_id, kb_id FROM project_knowledge_bases \
         WHERE tenant_id = $1 AND project_id = ANY($2)",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(project_ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mut kb_ids: Vec<Uuid> = links.iter().map(|(_, kb_id)| *kb_id).collect();
    kb_ids.sort_unstable();
    kb_ids.dedup();
    let visible = visible_kbs_in_scope(tx, user, &KbScope::Only(kb_ids)).await?;
    let mut counts = HashMap::new();
    for (project_id, _) in links.iter().filter(|(_, kb_id)| visible.contains(kb_id)) {
        *counts.entry(*project_id).or_insert(0) += 1;
    }
    Ok(counts)
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_project_files, upload_project_file))
        .layer(DefaultBodyLimit::max(UPLOAD_BODY_LIMIT))
        .routes(routes!(create_project_text))
        .routes(routes!(get_project_file_content))
        .routes(routes!(delete_project_file))
        .routes(routes!(list_project_kbs, link_project_kb))
        .routes(routes!(unlink_project_kb))
}
