//! Confirmed Motion frame still proofs (§7.6): bounded private renders, live authorization on
//! delayed dispatch and before returning bytes, and cleanup owned outside the HTTP future.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use agents_db::rbac::{AccessLevel, AuthzRequest};
use agents_kernel::{ApiError, ErrorCode, TenantId, UserId};
use agents_motion::Stills;
use agents_prism::{
    ValidateOptions, motion_build_key, motion_design_revision, motion_media_manifest_sha256,
    motion_poster_object_key, motion_still_object_key, validate_scene,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use sha2::{Digest as _, Sha256};
use sqlx::PgConnection;
use tokio::sync::Semaphore;
use uuid::Uuid;

use super::prism_motion_media::invite_media_base;
use super::shared::{authenticate, authorize, tenant_tx};
use crate::AppState;
use crate::routes_workspace::common::internal;

const MAX_PROOF_RENDERS: usize = 2;
const MAX_PROOF_QUEUE: usize = 8;
const PROOF_RENDER_WAIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
struct StillMeta {
    asset_id: String,
    sha256: String,
    width: u32,
    height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FrameProofMeta {
    body: String,
    poster_sha256: String,
    poster_width: u32,
    poster_height: u32,
    engine_fingerprint: String,
    build_key: String,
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

pub(super) async fn load_frame_proof(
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
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 ORDER BY asset_id",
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
        build_key: saved_build,
        stills,
    }))
}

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

fn proof_slots() -> &'static Arc<Semaphore> {
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SLOTS.get_or_init(|| Arc::new(Semaphore::new(MAX_PROOF_RENDERS)))
}

fn proof_queue() -> &'static Arc<Semaphore> {
    static QUEUE: OnceLock<Arc<Semaphore>> = OnceLock::new();
    QUEUE.get_or_init(|| Arc::new(Semaphore::new(MAX_PROOF_QUEUE)))
}

#[derive(Clone)]
pub(super) enum ProofCaller {
    Member {
        user_id: UserId,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
    },
    Invite {
        token: String,
    },
}

impl ProofCaller {
    async fn revalidate_exact(
        &self,
        state: &AppState,
        tenant: Uuid,
        prism_id: Uuid,
        version: i32,
        frame: i64,
    ) -> Result<FrameProofMeta, ApiError> {
        match self {
            Self::Member {
                user_id,
                method,
                uri,
                headers,
            } => {
                let principal = authenticate(state, method, uri, headers).await?;
                if principal.tenant_id.as_uuid() != tenant || principal.user_id != *user_id {
                    return Err(ApiError::new(ErrorCode::NotFound));
                }
                let mut tx = tenant_tx(state, &principal).await?;
                authorize(
                    &mut tx,
                    &AuthzRequest {
                        user_id: principal.user_id,
                        feature_key: "prisms".to_owned(),
                        permission: "prism.view".to_owned(),
                        resource_kind: "prism".to_owned(),
                        resource_id: prism_id,
                        required_level: AccessLevel::View,
                        target_org_unit_id: None,
                    },
                    ErrorCode::NotFound,
                )
                .await?;
                let meta = load_frame_proof(tx.conn(), tenant, prism_id, version, frame).await?;
                tx.commit().await.map_err(|_| internal())?;
                meta.ok_or_else(|| ApiError::new(ErrorCode::NotFound))
            }
            Self::Invite { token } => {
                let Some((live_tenant, live_prism, live_version)) =
                    invite_media_base(state, token).await?
                else {
                    return Err(ApiError::new(ErrorCode::NotFound));
                };
                if live_tenant != tenant || live_prism != prism_id || live_version != version {
                    return Err(ApiError::new(ErrorCode::NotFound));
                }
                let Some(pool) = &state.db else {
                    return Err(ApiError::new(ErrorCode::NotFound));
                };
                let mut tx = pool
                    .begin_tenant(TenantId::from_uuid(tenant), None)
                    .await
                    .map_err(|_| internal())?;
                let meta = load_frame_proof(tx.conn(), tenant, prism_id, version, frame).await?;
                tx.commit().await.map_err(|_| internal())?;
                meta.ok_or_else(|| ApiError::new(ErrorCode::NotFound))
            }
        }
    }
}

async fn fetch_object(state: &AppState, key: String) -> Result<Vec<u8>, ApiError> {
    match state.storage.get(&key).await {
        Ok(bytes) => Ok(bytes),
        Err(err) if err.code == ErrorCode::NotFound => Err(ApiError::new(ErrorCode::NotFound)),
        Err(_) => Err(internal()),
    }
}

async fn verified_poster(
    state: &AppState,
    tenant: Uuid,
    meta: &FrameProofMeta,
) -> Result<Vec<u8>, ApiError> {
    let key = motion_poster_object_key(&tenant.to_string(), &meta.poster_sha256);
    let poster = fetch_object(state, key).await?;
    if !digest_matches(&poster, &meta.poster_sha256)
        || !valid_png_dims(&poster, meta.poster_width, meta.poster_height)
    {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    Ok(poster)
}

async fn verified_stills(
    state: &AppState,
    tenant: Uuid,
    meta: &FrameProofMeta,
) -> Result<Vec<(String, Vec<u8>)>, ApiError> {
    let tenant_text = tenant.to_string();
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
    Ok(stills)
}

#[allow(
    clippy::too_many_arguments,
    reason = "the owned proof job carries caller, version, frame and validated artifact metadata"
)]
async fn run_proof_job(
    state: AppState,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    frame: i64,
    initial_meta: FrameProofMeta,
    caller: ProofCaller,
) -> Result<Response, ApiError> {
    let _queued = proof_queue()
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::new(ErrorCode::RateLimited))?;
    let _active = tokio::time::timeout(PROOF_RENDER_WAIT, proof_slots().clone().acquire_owned())
        .await
        .map_err(|_| ApiError::new(ErrorCode::RateLimited))?
        .map_err(|_| ApiError::new(ErrorCode::RateLimited))?;
    let meta = caller
        .revalidate_exact(&state, tenant, prism_id, version, frame)
        .await?;
    if meta != initial_meta {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    let poster = verified_poster(&state, tenant, &meta).await?;
    if frame == 0 {
        let latest = caller
            .revalidate_exact(&state, tenant, prism_id, version, frame)
            .await?;
        if latest != meta {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        return confirmed_frame_response(poster, version, 0, &meta.engine_fingerprint);
    }
    let Ok(frame_u32) = u32::try_from(frame) else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let stills = verified_stills(&state, tenant, &meta).await?;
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
    let latest = caller
        .revalidate_exact(&state, tenant, prism_id, version, frame)
        .await?;
    if latest != meta {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    confirmed_frame_response(png, version, frame, &meta.engine_fingerprint)
}

/// Schedules one owned proof job. Dropping the HTTP future leaves the bounded job to finish and
/// always clean up its temporary root and container; permits are released only after teardown.
pub(super) async fn deliver_confirmed_frame(
    state: AppState,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
    frame: i64,
    meta: FrameProofMeta,
    caller: ProofCaller,
) -> Result<Response, ApiError> {
    let job = tokio::spawn(run_proof_job(
        state, tenant, prism_id, version, frame, meta, caller,
    ));
    match job.await {
        Ok(result) => result,
        Err(_) => Err(internal()),
    }
}
