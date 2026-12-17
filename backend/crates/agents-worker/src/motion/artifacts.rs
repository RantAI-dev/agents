//! Idempotent production of Motion stills and poster (§7.5, §7.6).
//!
//! Both the API fast path and the recovery sweep claim through [`claim_artifact_render`], and
//! every terminal write is fenced on that claim so a stale renderer cannot overwrite a newer one.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_kernel::{ErrorCode, TenantId};
use agents_motion::Stills;
use agents_prism::{
    motion_build_key, motion_design_revision, motion_media_manifest_sha256,
    motion_poster_object_key, motion_still_object_key,
};
use agents_storage::ObjectStore;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::files::{MotionFileError, revalidate_proposal_files, revalidate_version_files};
use super::render::{RenderFailure, render_prepare};

type LockedProposal = (
    String,
    i32,
    Option<String>,
    Option<String>,
    bool,
    Option<i32>,
);

/// A `rendering` claim older than this is abandoned and may be reclaimed by the sweep.
pub const ARTIFACT_CLAIM_LEASE_SECS: i64 = 600;
/// A `failed` artifact is attempted at most this many times before it waits for a new input.
pub const ARTIFACT_ATTEMPT_CAP: i32 = 3;
/// Minimum wait after a failure before the sweep retries it.
pub const ARTIFACT_RETRY_BACKOFF_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderOutcome {
    Rendered,
    /// Already claimed, ready for this input, or terminal until the input changes.
    Skipped,
    /// A newer claim took the row before this renderer could publish.
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RenderClaim {
    attempts: i32,
    claimed_at: DateTime<Utc>,
    engine_fingerprint: String,
}

pub(crate) fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

pub(crate) fn normalize_declared_hash(raw: &str) -> Option<String> {
    let body = raw.strip_prefix("sha256:").unwrap_or(raw);
    (body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| body.to_ascii_lowercase())
}

pub(crate) fn poster_dimensions(width: i64, height: i64) -> Option<(u32, u32)> {
    match (width, height) {
        (1920, 1080) => Some((1280, 720)),
        (1080, 1920) => Some((720, 1280)),
        (1080, 1080) => Some((720, 720)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy)]
enum ArtifactFiles {
    Version { prism_id: Uuid, version: i32 },
    Proposal { prism_id: Uuid, proposal_id: Uuid },
}

fn file_error_code(error: MotionFileError) -> &'static str {
    match error {
        MotionFileError::NotFound => "asset_unavailable",
        MotionFileError::Internal => "internal",
    }
}

async fn load_asset_sources(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    scene: &agents_motion::schema::Scene,
    files: ArtifactFiles,
) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    if scene.assets.is_empty() {
        return Ok(Vec::new());
    }
    let tenant_uuid = tenant.as_uuid();
    let authorized = {
        let mut tx = pool
            .begin_tenant(tenant, None)
            .await
            .map_err(|_| "internal")?;
        let authorized = match files {
            ArtifactFiles::Version { prism_id, version } => {
                revalidate_version_files(tx.conn(), tenant_uuid, prism_id, version, scene).await
            }
            ArtifactFiles::Proposal {
                prism_id,
                proposal_id,
            } => {
                revalidate_proposal_files(tx.conn(), tenant_uuid, prism_id, proposal_id, scene)
                    .await
            }
        }
        .map_err(file_error_code)?;
        tx.commit().await.map_err(|_| "internal")?;
        authorized
    };
    let mut out = Vec::with_capacity(scene.assets.len());
    for asset in &scene.assets {
        let Some(source) = authorized.get(&asset.id) else {
            return Err("asset_unavailable");
        };
        if !source.mime.eq_ignore_ascii_case(&asset.mime)
            || u64::try_from(source.byte_size).ok() != Some(asset.bytes)
        {
            return Err("asset_unavailable");
        }
        let expected = normalize_declared_hash(&asset.hash).ok_or("asset_unavailable")?;
        let bytes = store.get(&source.object_key).await.map_err(|err| {
            if err.code == ErrorCode::NotFound {
                "asset_unavailable"
            } else {
                "internal"
            }
        })?;
        if bytes.len() as u64 != asset.bytes || sha256_bytes_hex(&bytes) != expected {
            return Err("asset_unavailable");
        }
        out.push((asset.id.clone(), bytes));
    }
    Ok(out)
}

/// Atomically claims the right to render one version. Returns `None` when another caller holds a
/// live claim, a ready row already matches this input, or the artifact is terminal until config
/// changes.
async fn claim_artifact_render(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: Uuid,
    version: i32,
) -> Result<Option<RenderClaim>, &'static str> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool
        .begin_tenant(tenant, None)
        .await
        .map_err(|_| "internal")?;
    let version_row: Option<(String, String)> = sqlx::query_as(
        "SELECT p.kind, v.content_sha256 \
         FROM prisms p \
         JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let Some((kind, source_sha)) = version_row else {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    };
    if kind != "motion" {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    }
    // `unavailable` retries for its saved identity; a ready row is only replaced when its source
    // digest changes, so a fingerprint mismatch never overwrites an approved artifact.
    let claimed: Option<(i32, DateTime<Utc>, String)> = sqlx::query_as(
        "INSERT INTO prism_motion_artifacts \
           (tenant_id, prism_id, version, state, source_sha256, engine_fingerprint, \
            attempts, claimed_at, updated_at) \
         VALUES ($1, $2, $3, 'rendering', $4, $5, 1, now(), now()) \
         ON CONFLICT (tenant_id, prism_id, version) DO UPDATE SET \
           state = 'rendering', source_sha256 = EXCLUDED.source_sha256, \
           engine_fingerprint = prism_motion_artifacts.engine_fingerprint, build_key = NULL, \
           poster_sha256 = NULL, poster_width = NULL, poster_height = NULL, \
           attempts = prism_motion_artifacts.attempts + 1, \
           claimed_at = now(), error_code = NULL, updated_at = now() \
         WHERE NOT ( \
           prism_motion_artifacts.state = 'ready' \
           AND prism_motion_artifacts.source_sha256 = EXCLUDED.source_sha256 \
         ) AND ( \
           prism_motion_artifacts.state = 'pending' \
           OR (prism_motion_artifacts.state = 'rendering' \
               AND (prism_motion_artifacts.claimed_at IS NULL \
                    OR prism_motion_artifacts.claimed_at < now() - make_interval(secs => $6))) \
           OR (prism_motion_artifacts.state = 'failed' \
               AND prism_motion_artifacts.attempts < $7 \
               AND prism_motion_artifacts.updated_at < now() - make_interval(secs => $8)) \
           OR prism_motion_artifacts.state = 'unavailable' \
           OR (prism_motion_artifacts.state = 'ready' \
               AND prism_motion_artifacts.source_sha256 <> EXCLUDED.source_sha256) \
         ) \
         RETURNING attempts, claimed_at, engine_fingerprint",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(version)
    .bind(&source_sha)
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .bind(ARTIFACT_CLAIM_LEASE_SECS)
    .bind(ARTIFACT_ATTEMPT_CAP)
    .bind(ARTIFACT_RETRY_BACKOFF_SECS)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    tx.commit().await.map_err(|_| "internal")?;
    Ok(
        claimed.map(|(attempts, claimed_at, engine_fingerprint)| RenderClaim {
            attempts,
            claimed_at,
            engine_fingerprint,
        }),
    )
}

async fn mark_failure(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: Uuid,
    version: i32,
    claim: RenderClaim,
    code: &str,
) {
    let state_name = if code == "sandbox_unavailable" {
        "unavailable"
    } else {
        "failed"
    };
    let Ok(mut tx) = pool.begin_tenant(tenant, None).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE prism_motion_artifacts \
         SET state = $6, error_code = $7, poster_sha256 = NULL, poster_width = NULL, \
             poster_height = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
           AND state = 'rendering' AND attempts = $4 AND claimed_at = $5",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .bind(state_name)
    .bind(code)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

/// Renders and stores one version's poster/stills. Repeated calls are idempotent and share one
/// claim function with the recovery sweep.
pub async fn render_motion_artifacts(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    prism_id: Uuid,
    version: i32,
) -> Result<RenderOutcome, &'static str> {
    let Some(claim) = claim_artifact_render(pool, tenant, prism_id, version).await? else {
        return Ok(RenderOutcome::Skipped);
    };
    let tenant_uuid = tenant.as_uuid();
    type VersionRow = (String, String, Option<Value>, String);
    let (_kind, body, design_snapshot, _content_sha): VersionRow = {
        let mut tx = pool
            .begin_tenant(tenant, None)
            .await
            .map_err(|_| "internal")?;
        let row: Option<VersionRow> = sqlx::query_as(
            "SELECT p.kind, v.body_content, v.design_snapshot_json, v.content_sha256 \
             FROM prisms p \
             JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
               AND v.version = $3 \
             WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| "internal")?;
        let Some(row) = row else {
            tx.commit().await.map_err(|_| "internal")?;
            return Ok(RenderOutcome::Skipped);
        };
        if row.0 != "motion" {
            tx.commit().await.map_err(|_| "internal")?;
            return Ok(RenderOutcome::Skipped);
        }
        tx.commit().await.map_err(|_| "internal")?;
        row
    };
    let options = agents_prism::ValidateOptions { max_schema: 2 };
    let scene = match agents_prism::validate_scene(body.as_bytes(), options) {
        Ok(scene) => scene,
        Err(_) => {
            mark_failure(pool, tenant, prism_id, version, claim, "motion_invalid").await;
            return Err("motion_invalid");
        }
    };
    let Some((poster_width, poster_height)) = poster_dimensions(scene.width, scene.height) else {
        mark_failure(
            pool,
            tenant,
            prism_id,
            version,
            claim,
            "invalid_render_target",
        )
        .await;
        return Err("invalid_render_target");
    };
    let sources = match load_asset_sources(
        pool,
        store,
        tenant,
        &scene,
        ArtifactFiles::Version { prism_id, version },
    )
    .await
    {
        Ok(sources) => sources,
        Err(code) => {
            mark_failure(pool, tenant, prism_id, version, claim, code).await;
            return Err(code);
        }
    };
    let prepared = match render_prepare(
        body.as_bytes(),
        &sources,
        &format!("{prism_id}-v{version}"),
        claim.attempts,
        &claim.engine_fingerprint,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(RenderFailure { code }) => {
            mark_failure(pool, tenant, prism_id, version, claim, code).await;
            return Err(code);
        }
    };
    if prepared.stills.len() != scene.assets.len() {
        mark_failure(pool, tenant, prism_id, version, claim, "verify_failed").await;
        return Err("verify_failed");
    }
    let mut check_stills = Stills::new();
    let mut still_hashes = BTreeMap::new();
    let mut still_rows = Vec::new();
    for (asset, normalized) in scene.assets.iter().zip(prepared.stills.iter()) {
        if normalized.asset_id != asset.id {
            mark_failure(pool, tenant, prism_id, version, claim, "verify_failed").await;
            return Err("verify_failed");
        }
        if check_stills
            .insert_png(&asset.id, &normalized.png, asset.width, asset.height)
            .is_err()
        {
            mark_failure(pool, tenant, prism_id, version, claim, "asset_unavailable").await;
            return Err("asset_unavailable");
        }
        let sha = sha256_bytes_hex(&normalized.png);
        still_hashes.insert(asset.id.clone(), sha.clone());
        still_rows.push((
            asset.id.clone(),
            asset.hash.clone(),
            sha,
            normalized.png.as_slice(),
        ));
    }
    if check_stills
        .insert_png("__poster__", &prepared.poster, poster_width, poster_height)
        .is_err()
    {
        mark_failure(pool, tenant, prism_id, version, claim, "verify_failed").await;
        return Err("verify_failed");
    }
    let poster_sha = sha256_bytes_hex(&prepared.poster);
    let tenant_text = tenant_uuid.to_string();
    for (_, _, sha, png) in &still_rows {
        if store
            .put(
                &motion_still_object_key(&tenant_text, sha),
                png,
                "image/png",
            )
            .await
            .is_err()
        {
            mark_failure(pool, tenant, prism_id, version, claim, "internal").await;
            return Err("internal");
        }
    }
    if store
        .put(
            &motion_poster_object_key(&tenant_text, &poster_sha),
            &prepared.poster,
            "image/png",
        )
        .await
        .is_err()
    {
        mark_failure(pool, tenant, prism_id, version, claim, "internal").await;
        return Err("internal");
    }
    let font_manifest = agents_motion::font_manifest_hash();
    let normalized_media = motion_media_manifest_sha256(&still_hashes);
    let build_key = motion_build_key(
        body.as_bytes(),
        &scene.assets,
        &still_hashes,
        &font_manifest,
        &motion_design_revision(design_snapshot.as_ref()),
        &claim.engine_fingerprint,
    );
    let mut tx = pool
        .begin_tenant(tenant, None)
        .await
        .map_err(|_| "internal")?;
    let locked: Option<(String, i32, DateTime<Utc>, String)> = sqlx::query_as(
        "SELECT state, attempts, claimed_at, engine_fingerprint FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let owns_claim = locked.is_some_and(|(state, attempts, claimed_at, engine_fingerprint)| {
        state == "rendering"
            && attempts == claim.attempts
            && claimed_at == claim.claimed_at
            && engine_fingerprint == claim.engine_fingerprint
    });
    if !owns_claim {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(RenderOutcome::Superseded);
    }
    for (asset_id, source_sha, sha, png) in &still_rows {
        let width = scene
            .assets
            .iter()
            .find(|asset| &asset.id == asset_id)
            .map_or(0_i64, |asset| i64::from(asset.width));
        let height = scene
            .assets
            .iter()
            .find(|asset| &asset.id == asset_id)
            .map_or(0_i64, |asset| i64::from(asset.height));
        sqlx::query(
            "INSERT INTO prism_motion_stills \
               (tenant_id, prism_id, version, asset_id, source_sha256, sha256, width, height, \
                byte_size, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now()) \
             ON CONFLICT (tenant_id, prism_id, version, asset_id) DO UPDATE SET \
               source_sha256 = EXCLUDED.source_sha256, sha256 = EXCLUDED.sha256, \
               width = EXCLUDED.width, height = EXCLUDED.height, \
               byte_size = EXCLUDED.byte_size, updated_at = now()",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .bind(asset_id)
        .bind(source_sha)
        .bind(sha)
        .bind(width)
        .bind(height)
        .bind(i64::try_from(png.len()).unwrap_or(0))
        .execute(tx.conn())
        .await
        .map_err(|_| "internal")?;
    }
    let updated = sqlx::query(
        "UPDATE prism_motion_artifacts \
         SET state = 'ready', build_key = $6, poster_sha256 = $7, poster_width = $8, \
             poster_height = $9, font_manifest_hash = $10, normalized_media_sha256 = $11, \
             approved_at = now(), error_code = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
           AND state = 'rendering' AND attempts = $4 AND claimed_at = $5 \
           AND engine_fingerprint = $12",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(version)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .bind(&build_key)
    .bind(&poster_sha)
    .bind(i64::from(poster_width))
    .bind(i64::from(poster_height))
    .bind(&font_manifest)
    .bind(&normalized_media)
    .bind(&claim.engine_fingerprint)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?
    .rows_affected();
    if updated == 0 {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(RenderOutcome::Superseded);
    }
    tx.commit().await.map_err(|_| "internal")?;
    Ok(RenderOutcome::Rendered)
}

/// Atomically claims the right to render a ready proposal's candidate stills. The candidate body
/// is immutable once ready, so the claim is fenced on its digest and the engine fingerprint.
async fn claim_proposal_artifact_render(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<Option<(RenderClaim, String, String)>, &'static str> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool
        .begin_tenant(tenant, None)
        .await
        .map_err(|_| "internal")?;
    let proposal: Option<(String, Option<String>, Option<String>, bool)> = sqlx::query_as(
        "SELECT state, candidate_body, candidate_digest, expires_at > now() \
         FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR SHARE",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let Some((state, candidate_body, candidate_digest, unexpired)) = proposal else {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    };
    let (Some(body), Some(digest)) = (candidate_body, candidate_digest) else {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    };
    if !matches!(state.as_str(), "validating" | "ready" | "accepted")
        || (state == "validating" && !unexpired)
    {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    }
    let claimed: Option<(i32, DateTime<Utc>, String)> = sqlx::query_as(
        "INSERT INTO prism_motion_proposal_artifacts \
           (tenant_id, prism_id, proposal_id, state, source_sha256, engine_fingerprint, \
            attempts, claimed_at, updated_at) \
         VALUES ($1, $2, $3, 'rendering', $4, $5, 1, now(), now()) \
         ON CONFLICT (tenant_id, prism_id, proposal_id) DO UPDATE SET \
           state = 'rendering', source_sha256 = EXCLUDED.source_sha256, \
           engine_fingerprint = prism_motion_proposal_artifacts.engine_fingerprint, \
           attempts = prism_motion_proposal_artifacts.attempts + 1, \
           claimed_at = now(), error_code = NULL, updated_at = now() \
         WHERE NOT ( \
           prism_motion_proposal_artifacts.state = 'ready' \
           AND prism_motion_proposal_artifacts.source_sha256 = EXCLUDED.source_sha256 \
         ) AND ( \
           prism_motion_proposal_artifacts.state = 'pending' \
           OR (prism_motion_proposal_artifacts.state = 'rendering' \
               AND (prism_motion_proposal_artifacts.claimed_at IS NULL \
                    OR prism_motion_proposal_artifacts.claimed_at < now() - make_interval(secs => $6))) \
           OR (prism_motion_proposal_artifacts.state = 'failed' \
               AND prism_motion_proposal_artifacts.attempts < $7 \
               AND prism_motion_proposal_artifacts.updated_at < now() - make_interval(secs => $8)) \
           OR prism_motion_proposal_artifacts.state = 'unavailable' \
           OR (prism_motion_proposal_artifacts.state = 'ready' \
               AND prism_motion_proposal_artifacts.source_sha256 <> EXCLUDED.source_sha256) \
         ) \
         RETURNING attempts, claimed_at, engine_fingerprint",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .bind(&digest)
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .bind(ARTIFACT_CLAIM_LEASE_SECS)
    .bind(ARTIFACT_ATTEMPT_CAP)
    .bind(ARTIFACT_RETRY_BACKOFF_SECS)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    tx.commit().await.map_err(|_| "internal")?;
    Ok(claimed.map(|(attempts, claimed_at, engine_fingerprint)| {
        (
            RenderClaim {
                attempts,
                claimed_at,
                engine_fingerprint,
            },
            body,
            digest,
        )
    }))
}

async fn mark_proposal_failure(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: RenderClaim,
    code: &str,
) {
    let retryable = matches!(code, "sandbox_unavailable" | "timeout");
    let state_name = if retryable { "unavailable" } else { "failed" };
    let Ok(mut tx) = pool.begin_tenant(tenant, None).await else {
        return;
    };
    let updated = sqlx::query(
        "UPDATE prism_motion_proposal_artifacts \
         SET state = $4, error_code = $5, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 \
           AND state = 'rendering' AND attempts = $6 AND claimed_at = $7",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(state_name)
    .bind(code)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .execute(tx.conn())
    .await
    .map(|result| result.rows_affected())
    .unwrap_or(0);
    if updated == 1 && !retryable {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposals \
             SET state = 'failed', error_code = $4, diagnostics_json = $5, \
                 operations_json = '[]'::jsonb, outcomes_json = '[]'::jsonb, \
                 candidate_digest = NULL, candidate_body = NULL, duration_delta_frames = 0, \
                 affected_scope_json = '{}'::jsonb, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND state = 'validating'",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(code)
        .bind(serde_json::json!(["The preview could not be verified."]))
        .execute(tx.conn())
        .await;
    }
    let _ = tx.commit().await;
}

/// Normalizes a proposal candidate's assets through the same isolated render child as version
/// stills and stores them under content-addressed tenant keys. Idempotent and fenced on the claim.
pub async fn render_motion_proposal_artifacts(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<RenderOutcome, &'static str> {
    if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).proposals {
        return Ok(RenderOutcome::Skipped);
    }
    let Some((claim, body, digest)) =
        claim_proposal_artifact_render(pool, tenant, prism_id, proposal_id).await?
    else {
        return Ok(RenderOutcome::Skipped);
    };
    let tenant_uuid = tenant.as_uuid();
    let scene = match agents_prism::validate_scene(
        body.as_bytes(),
        agents_prism::ValidateOptions { max_schema: 2 },
    ) {
        Ok(scene) => scene,
        Err(_) => {
            mark_proposal_failure(pool, tenant, prism_id, proposal_id, claim, "motion_invalid")
                .await;
            return Err("motion_invalid");
        }
    };
    let sources = match load_asset_sources(
        pool,
        store,
        tenant,
        &scene,
        ArtifactFiles::Proposal {
            prism_id,
            proposal_id,
        },
    )
    .await
    {
        Ok(sources) => sources,
        Err(code) => {
            mark_proposal_failure(pool, tenant, prism_id, proposal_id, claim, code).await;
            return Err(code);
        }
    };
    let prepared = match render_prepare(
        body.as_bytes(),
        &sources,
        &format!("{prism_id}-p-{proposal_id}"),
        claim.attempts,
        &claim.engine_fingerprint,
    )
    .await
    {
        Ok(prepared) => prepared,
        Err(RenderFailure { code }) => {
            mark_proposal_failure(pool, tenant, prism_id, proposal_id, claim, code).await;
            return Err(code);
        }
    };
    if prepared.stills.len() != scene.assets.len() {
        mark_proposal_failure(pool, tenant, prism_id, proposal_id, claim, "verify_failed").await;
        return Err("verify_failed");
    }
    let mut check_stills = Stills::new();
    let mut still_rows = Vec::new();
    for (asset, normalized) in scene.assets.iter().zip(prepared.stills.iter()) {
        if normalized.asset_id != asset.id {
            mark_proposal_failure(pool, tenant, prism_id, proposal_id, claim, "verify_failed")
                .await;
            return Err("verify_failed");
        }
        if check_stills
            .insert_png(&asset.id, &normalized.png, asset.width, asset.height)
            .is_err()
        {
            mark_proposal_failure(
                pool,
                tenant,
                prism_id,
                proposal_id,
                claim,
                "asset_unavailable",
            )
            .await;
            return Err("asset_unavailable");
        }
        let sha = sha256_bytes_hex(&normalized.png);
        still_rows.push((
            asset.id.clone(),
            asset.hash.clone(),
            sha,
            normalized.png.as_slice(),
        ));
    }
    let tenant_text = tenant_uuid.to_string();
    for (_, _, sha, png) in &still_rows {
        if store
            .put(
                &motion_still_object_key(&tenant_text, sha),
                png,
                "image/png",
            )
            .await
            .is_err()
        {
            mark_proposal_failure(pool, tenant, prism_id, proposal_id, claim, "internal").await;
            return Err("internal");
        }
    }
    let mut tx = pool
        .begin_tenant(tenant, None)
        .await
        .map_err(|_| "internal")?;
    // Proposal then artifact; the expected head is read without a row lock so recovery on the
    // maintenance role does not need UPDATE rights on shared Prism rows.
    let prism_locked: Option<(String, i32)> = sqlx::query_as(
        "SELECT kind, latest_version FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let proposal_locked: Option<LockedProposal> = sqlx::query_as(
        "SELECT state, base_version, candidate_digest, candidate_body, expires_at > now(), \
                    accepted_version \
             FROM prism_motion_proposals \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let locked: Option<(String, i32, DateTime<Utc>)> = sqlx::query_as(
        "SELECT state, attempts, claimed_at FROM prism_motion_proposal_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let owns_claim = locked.is_some_and(|(state, attempts, claimed_at)| {
        state == "rendering" && attempts == claim.attempts && claimed_at == claim.claimed_at
    });
    let proposal_current = proposal_locked.as_ref().is_some_and(
        |(state, _, candidate_digest, candidate_body, _, _)| {
            matches!(state.as_str(), "validating" | "ready" | "accepted")
                && candidate_digest.as_deref() == Some(digest.as_str())
                && candidate_body.as_deref() == Some(body.as_str())
        },
    );
    if !owns_claim || !proposal_current {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(RenderOutcome::Superseded);
    }
    for (asset_id, source_sha, sha, png) in &still_rows {
        let width = scene
            .assets
            .iter()
            .find(|asset| &asset.id == asset_id)
            .map_or(0_i64, |asset| i64::from(asset.width));
        let height = scene
            .assets
            .iter()
            .find(|asset| &asset.id == asset_id)
            .map_or(0_i64, |asset| i64::from(asset.height));
        sqlx::query(
            "INSERT INTO prism_motion_proposal_stills \
               (tenant_id, prism_id, proposal_id, asset_id, source_sha256, sha256, width, height, \
                byte_size, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now()) \
             ON CONFLICT (tenant_id, prism_id, proposal_id, asset_id) DO UPDATE SET \
               source_sha256 = EXCLUDED.source_sha256, sha256 = EXCLUDED.sha256, \
               width = EXCLUDED.width, height = EXCLUDED.height, \
               byte_size = EXCLUDED.byte_size, updated_at = now()",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(proposal_id)
        .bind(asset_id)
        .bind(source_sha)
        .bind(sha)
        .bind(width)
        .bind(height)
        .bind(i64::try_from(png.len()).unwrap_or(0))
        .execute(tx.conn())
        .await
        .map_err(|_| "internal")?;
    }
    let updated = sqlx::query(
        "UPDATE prism_motion_proposal_artifacts \
         SET state = 'ready', error_code = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 \
           AND state = 'rendering' AND attempts = $4 AND claimed_at = $5",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?
    .rows_affected();
    if updated == 0 {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(RenderOutcome::Superseded);
    }
    if let Some((state, base_version, _, _, unexpired, accepted_version)) = proposal_locked
        && state == "validating"
        && unexpired
        && accepted_version.is_none()
        && prism_locked
            .as_ref()
            .is_some_and(|(kind, latest)| kind == "motion" && *latest == base_version)
    {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposals \
             SET state = 'ready', updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND state = 'validating' \
               AND candidate_digest = $4 AND candidate_body = $5 \
               AND expires_at > now() AND accepted_version IS NULL",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(proposal_id)
        .bind(&digest)
        .bind(&body)
        .execute(tx.conn())
        .await;
    }
    tx.commit().await.map_err(|_| "internal")?;
    Ok(RenderOutcome::Rendered)
}
