//! Motion media routes: normalized stills and version posters for members and invitees (§7.5).

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode, TenantId};
use agents_motion::Stills;
use agents_prism::{
    ValidateOptions, motion_build_key, motion_design_revision, motion_media_manifest_sha256,
    motion_poster_object_key, motion_still_object_key, validate_scene,
};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use tokio::sync::Semaphore;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::prism_invite_comments::{invite_scope, resolve_invite_tenant, valid_invite_token_shape};
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_workspace::common::internal;

fn png_response(bytes: Vec<u8>) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=604800"),
    );
    (StatusCode::OK, headers, bytes).into_response()
}

async fn load_still_sha(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    asset_id: &str,
) -> Result<Option<String>, ApiError> {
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
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let Some((kind, body)) = row else {
        return Ok(None);
    };
    if kind != "motion" {
        return Ok(None);
    }
    let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })
        .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
    if !scene.assets.iter().any(|asset| asset.id == asset_id) {
        return Ok(None);
    }
    agents_worker::motion::revalidate_version_files(conn, tenant, prism_id, version, &scene)
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
    let sha: Option<String> = sqlx::query_scalar(
        "SELECT sha256 FROM prism_motion_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND asset_id = $4",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(asset_id)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    Ok(sha)
}

async fn load_poster_sha(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<String>, ApiError> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT p.kind, v.body_content FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let Some((kind, body)) = row else {
        return Ok(None);
    };
    if kind != "motion" {
        return Ok(None);
    }
    let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })
        .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
    agents_worker::motion::revalidate_version_files(conn, tenant, prism_id, version, &scene)
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
    let sha: Option<String> = sqlx::query_scalar(
        "SELECT poster_sha256 FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND state = 'ready'",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    Ok(sha)
}

struct StillMeta {
    asset_id: String,
    sha256: String,
    width: u32,
    height: u32,
}

struct FrameProofMeta {
    body: String,
    poster_sha256: String,
    poster_width: u32,
    poster_height: u32,
    engine_fingerprint: String,
    stills: Vec<StillMeta>,
}

#[derive(sqlx::FromRow)]
struct FrameProofRow {
    body_content: String,
    content_sha256: String,
    design_snapshot_json: Option<serde_json::Value>,
    state: String,
    source_sha256: String,
    build_key: Option<String>,
    font_manifest_hash: String,
    normalized_media_sha256: Option<String>,
    poster_sha256: Option<String>,
    poster_width: Option<i32>,
    poster_height: Option<i32>,
    engine_fingerprint: String,
}

fn proof_dimensions(width: i64, height: i64) -> Option<(u32, u32)> {
    match (width, height) {
        (1920, 1080) => Some((1280, 720)),
        (1080, 1920) => Some((720, 1280)),
        (1080, 1080) => Some((720, 720)),
        _ => None,
    }
}

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn digest_matches(bytes: &[u8], expected: &str) -> bool {
    sha256_bytes_hex(bytes).eq_ignore_ascii_case(expected)
}

fn valid_png_dims(bytes: &[u8], width: u32, height: u32) -> bool {
    let mut check = Stills::new();
    check.insert_png("__proof__", bytes, width, height).is_ok()
}

fn valid_engine_fingerprint(value: &str) -> bool {
    value
        .strip_prefix("motion-engine/")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

async fn load_frame_proof(
    conn: &mut PgConnection,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    frame: i64,
) -> Result<Option<FrameProofMeta>, ApiError> {
    let row: Option<FrameProofRow> = sqlx::query_as(
        "SELECT v.body_content, v.content_sha256, v.design_snapshot_json, a.state, \
                a.source_sha256, a.build_key, a.font_manifest_hash, a.normalized_media_sha256, \
                a.poster_sha256, a.poster_width, a.poster_height, a.engine_fingerprint \
         FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         JOIN prism_motion_artifacts a ON a.tenant_id = v.tenant_id \
           AND a.prism_id = v.prism_id AND a.version = v.version \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.kind = 'motion' \
           AND p.deleted_at IS NULL AND a.state = 'ready' \
           AND a.poster_sha256 IS NOT NULL AND a.poster_width IS NOT NULL \
           AND a.poster_height IS NOT NULL",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.state != "ready" {
        return Ok(None);
    }
    let scene = validate_scene(
        row.body_content.as_bytes(),
        ValidateOptions { max_schema: 2 },
    )
    .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
    agents_worker::motion::revalidate_version_files(conn, tenant, prism_id, version, &scene)
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
    let Ok(duration) = u32::try_from(scene.duration_frames) else {
        return Ok(None);
    };
    if duration == 0
        || frame < 0
        || u64::try_from(frame)
            .ok()
            .is_none_or(|f| f >= u64::from(duration))
    {
        return Ok(None);
    }
    let Some((poster_width, poster_height)) = proof_dimensions(scene.width, scene.height) else {
        return Ok(None);
    };
    if row.poster_width != i32::try_from(poster_width).ok()
        || row.poster_height != i32::try_from(poster_height).ok()
    {
        return Ok(None);
    }
    let Some(poster_sha) = row.poster_sha256 else {
        return Ok(None);
    };
    if poster_sha.len() != 64 || !poster_sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let still_rows: Vec<(String, String, i32, i32)> = sqlx::query_as(
        "SELECT asset_id, sha256, width, height FROM prism_motion_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let mut hashes = BTreeMap::new();
    let mut stills = Vec::with_capacity(still_rows.len());
    for (asset_id, sha, width, height) in still_rows {
        let Some(asset) = scene.assets.iter().find(|asset| asset.id == asset_id) else {
            return Ok(None);
        };
        if hashes.contains_key(&asset_id)
            || i32::try_from(asset.width).ok() != Some(width)
            || i32::try_from(asset.height).ok() != Some(height)
            || sha.len() != 64
            || !sha.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Ok(None);
        }
        hashes.insert(asset_id.clone(), sha.clone());
        stills.push(StillMeta {
            asset_id,
            sha256: sha,
            width: asset.width,
            height: asset.height,
        });
    }
    if hashes.len() != scene.assets.len() {
        return Ok(None);
    }
    let Some(saved_build) = row.build_key else {
        return Ok(None);
    };
    if row.font_manifest_hash.is_empty()
        || row.source_sha256 != row.content_sha256
        || !valid_engine_fingerprint(&row.engine_fingerprint)
    {
        return Ok(None);
    }
    let Some(saved_media) = row.normalized_media_sha256 else {
        return Ok(None);
    };
    if saved_media != motion_media_manifest_sha256(&hashes) {
        return Ok(None);
    }
    let recomputed = motion_build_key(
        row.body_content.as_bytes(),
        &scene.assets,
        &hashes,
        &row.font_manifest_hash,
        &motion_design_revision(row.design_snapshot_json.as_ref()),
        &row.engine_fingerprint,
    );
    if recomputed != saved_build {
        return Ok(None);
    }
    Ok(Some(FrameProofMeta {
        body: row.body_content,
        poster_sha256: poster_sha,
        poster_width,
        poster_height,
        engine_fingerprint: row.engine_fingerprint,
        stills,
    }))
}

const MAX_PROOF_RENDERS: usize = 2;
const PROOF_RENDER_WAIT: Duration = Duration::from_secs(60);
static PROOF_SLOTS: OnceLock<Semaphore> = OnceLock::new();

fn confirmed_frame_response(
    bytes: Vec<u8>,
    version: i32,
    frame: i64,
    engine_fingerprint: &str,
) -> Result<Response, ApiError> {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("image/png"));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=604800"),
    );
    let version_value = HeaderValue::from_str(&version.to_string()).map_err(|_| internal())?;
    let frame_value = HeaderValue::from_str(&frame.to_string()).map_err(|_| internal())?;
    let fingerprint_value = HeaderValue::from_str(engine_fingerprint).map_err(|_| internal())?;
    headers.insert(
        axum::http::HeaderName::from_static("x-motion-version"),
        version_value,
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-motion-frame"),
        frame_value,
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-motion-engine-fingerprint"),
        fingerprint_value,
    );
    Ok((StatusCode::OK, headers, bytes).into_response())
}

async fn deliver_frame_proof(
    state: &AppState,
    tenant: Uuid,
    version: i32,
    frame: i64,
    meta: FrameProofMeta,
) -> Result<Response, ApiError> {
    let tenant_text = tenant.to_string();
    let poster_key = motion_poster_object_key(&tenant_text, &meta.poster_sha256);
    let poster = fetch_object(state, poster_key).await?;
    if !digest_matches(&poster, &meta.poster_sha256)
        || !valid_png_dims(&poster, meta.poster_width, meta.poster_height)
    {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    if frame == 0 {
        return confirmed_frame_response(poster, version, 0, &meta.engine_fingerprint);
    }
    let Ok(frame_u32) = u32::try_from(frame) else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let mut stills = Vec::with_capacity(meta.stills.len());
    for still in &meta.stills {
        let key = motion_still_object_key(&tenant_text, &still.sha256);
        let bytes = fetch_object(state, key).await?;
        if !digest_matches(&bytes, &still.sha256)
            || !valid_png_dims(&bytes, still.width, still.height)
        {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        stills.push((still.asset_id.clone(), bytes));
    }
    let semaphore = PROOF_SLOTS.get_or_init(|| Semaphore::new(MAX_PROOF_RENDERS));
    let _permit = tokio::time::timeout(PROOF_RENDER_WAIT, semaphore.acquire())
        .await
        .map_err(|_| ApiError::new(ErrorCode::RateLimited))?
        .map_err(|_| ApiError::new(ErrorCode::RateLimited))?;
    let job_id = format!("proof-{}", Uuid::now_v7());
    let png = agents_worker::motion::render_motion_proof_frame(
        meta.body.as_bytes(),
        &stills,
        frame_u32,
        meta.poster_width,
        meta.poster_height,
        &job_id,
        0,
        &meta.engine_fingerprint,
    )
    .await
    .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
    if !valid_png_dims(&png, meta.poster_width, meta.poster_height) {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    confirmed_frame_response(png, version, frame, &meta.engine_fingerprint)
}

async fn fetch_object(state: &AppState, key: String) -> Result<Vec<u8>, ApiError> {
    match state.storage.get(&key).await {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.code == ErrorCode::NotFound => Err(ApiError::new(ErrorCode::NotFound)),
        Err(_) => Err(internal()),
    }
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/versions/{version}/motion/stills/{assetId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path), ("version" = i32, Path), ("assetId" = String, Path)
    ),
    responses(
        (status = 200, description = "Normalized PNG still for an asset of this version", body = Vec<u8>),
        (status = 401), (status = 404)
    )
)]
async fn get_motion_still(
    State(state): State<AppState>,
    Path((id, version, asset_id)): Path<(Uuid, i32, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await?;
        let sha = load_still_sha(tx.conn(), tenant, id, version, &asset_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_still_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/versions/{version}/motion/poster", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("version" = i32, Path)),
    responses(
        (status = 200, description = "Rendered PNG poster of this version", body = Vec<u8>),
        (status = 401), (status = 404)
    )
)]
async fn get_motion_poster(
    State(state): State<AppState>,
    Path((id, version)): Path<(Uuid, i32)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await?;
        let sha = load_poster_sha(tx.conn(), tenant, id, version).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_poster_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/versions/{version}/motion/frames/{frame}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path), ("version" = i32, Path),
        ("frame" = i64, Path, description = "Film frame number; in-range frames are served as confirmed proof stills")
    ),
    responses(
        (status = 200, description = "Confirmed version-bound PNG still of the requested frame, with X-Motion-Version, X-Motion-Frame and X-Motion-Engine-Fingerprint headers", body = Vec<u8>),
        (status = 401), (status = 404)
    )
)]
async fn get_motion_frame(
    State(state): State<AppState>,
    Path((id, version, frame)): Path<(Uuid, i32, i64)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize(
            &mut tx,
            &AuthzRequest {
                user_id: principal.user_id,
                feature_key: "prisms".to_owned(),
                permission: "prism.view".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: id,
                required_level: AccessLevel::View,
                target_org_unit_id: None,
            },
            ErrorCode::NotFound,
        )
        .await?;
        let meta = load_frame_proof(tx.conn(), tenant, id, version, frame).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(meta) = meta else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        deliver_frame_proof(&state, tenant, version, frame, meta).await
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

async fn invite_media_base(
    state: &AppState,
    token: &str,
) -> Result<Option<(Uuid, Uuid, i32)>, ApiError> {
    if !valid_invite_token_shape(token) {
        return Ok(None);
    }
    let Some((tenant, digest_hex)) = resolve_invite_tenant(state, token).await? else {
        return Ok(None);
    };
    let Some(pool) = &state.db else {
        return Ok(None);
    };
    let mut tx = pool
        .begin_tenant(TenantId::from_uuid(tenant), None)
        .await
        .map_err(|_| internal())?;
    let scope = invite_scope(tx.conn(), tenant, &digest_hex).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(scope.map(|(prism_id, version, _email)| (tenant, prism_id, version)))
}

/// `GET /s/invite/{token}/motion/stills/{assetId}`: invited version's normalized PNG only.
pub(crate) async fn invite_motion_still(
    State(state): State<AppState>,
    Path((token, asset_id)): Path<(String, String)>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let Some((tenant, prism_id, version)) = invite_media_base(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let sha = load_still_sha(tx.conn(), tenant, prism_id, version, &asset_id).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_still_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// `GET /s/invite/{token}/motion/poster`: invited version's poster only.
pub(crate) async fn invite_motion_poster(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let Some((tenant, prism_id, version)) = invite_media_base(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let sha = load_poster_sha(tx.conn(), tenant, prism_id, version).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_poster_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get, path = "/v1/prisms/{id}/motion/proposals/{proposalId}/stills/{assetId}", tag = "prisms",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path), ("proposalId" = Uuid, Path), ("assetId" = String, Path)
    ),
    responses(
        (status = 200, description = "Normalized PNG still for a candidate asset", body = Vec<u8>),
        (status = 401), (status = 403), (status = 404)
    )
)]
async fn get_motion_proposal_still(
    State(state): State<AppState>,
    Path((id, proposal_id, asset_id)): Path<(Uuid, Uuid, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let tenant = principal.tenant_id.as_uuid();
        let mut tx = tenant_tx(&state, &principal).await?;
        super::motion_proposals::require_proposal_editor(&mut tx, principal.user_id, id).await?;
        let candidate: Option<String> = sqlx::query_scalar(
            "SELECT p.candidate_body FROM prism_motion_proposals p \
             JOIN prisms pr ON pr.tenant_id = p.tenant_id AND pr.id = p.prism_id \
               AND pr.deleted_at IS NULL AND pr.kind = 'motion' \
             WHERE p.tenant_id = $1 AND p.prism_id = $2 AND p.id = $3 \
               AND p.candidate_body IS NOT NULL",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some(candidate) = candidate else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let scene = validate_scene(candidate.as_bytes(), ValidateOptions { max_schema: 2 })
            .map_err(|_| ApiError::new(ErrorCode::NotFound))?;
        if !scene.assets.iter().any(|asset| asset.id == asset_id) {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        agents_worker::motion::revalidate_proposal_files(
            tx.conn(),
            tenant,
            id,
            proposal_id,
            &scene,
        )
        .await
        .map_err(|err| match err {
            agents_worker::motion::MotionFileError::NotFound => ApiError::new(ErrorCode::NotFound),
            agents_worker::motion::MotionFileError::Internal => internal(),
        })?;
        let sha: Option<String> = sqlx::query_scalar(
            "SELECT sha256 FROM prism_motion_proposal_stills \
             WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 AND asset_id = $4",
        )
        .bind(tenant)
        .bind(id)
        .bind(proposal_id)
        .bind(&asset_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(sha) = sha else {
            if agents_worker::motion::MotionSwitches::from_env(tenant).proposals {
                super::prism_motion_post::schedule_proposal_artifacts(
                    state.clone(),
                    tenant,
                    id,
                    proposal_id,
                );
            }
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let key = motion_still_object_key(&tenant.to_string(), &sha);
        let bytes = fetch_object(&state, key).await?;
        Ok(png_response(bytes))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// `GET /s/invite/{token}/motion/frames/{frame}`: invited version's confirmed frame still only.
pub(crate) async fn invite_motion_frame(
    State(state): State<AppState>,
    Path((token, frame)): Path<(String, i64)>,
) -> Response {
    let req_id = request_id::current();
    let result: Result<Response, ApiError> = async {
        let Some((tenant, prism_id, version)) = invite_media_base(&state, &token).await? else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| internal())?;
        let meta = load_frame_proof(tx.conn(), tenant, prism_id, version, frame).await?;
        tx.commit().await.map_err(|_| internal())?;
        let Some(meta) = meta else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        deliver_frame_proof(&state, tenant, version, frame, meta).await
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(crate) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_motion_still))
        .routes(routes!(get_motion_poster))
        .routes(routes!(get_motion_frame))
        .routes(routes!(get_motion_proposal_still))
}
