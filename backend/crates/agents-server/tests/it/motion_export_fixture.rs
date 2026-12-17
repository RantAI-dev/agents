//! Shared fixture for seeding post-0086 Motion artifact rows in server integration tests.
//!
//! Every positive source-only export control persists a verified `ready` artifact row matching
//! the immutable version's derived build key and saved engine fingerprint.

use std::collections::BTreeMap;
use std::error::Error;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_motion::{ENGINE_FINGERPRINT, ValidateOptions, font_manifest_hash, validate_scene};
use agents_prism::{motion_build_key, motion_design_revision, motion_media_manifest_sha256};
use serde_json::Value;
use uuid::Uuid;

type BoxError = Box<dyn Error>;

#[allow(
    clippy::too_many_arguments,
    reason = "fixture helper mirrors stored artifact columns"
)]
pub(crate) async fn insert_artifact(
    pool: &DbPool,
    tenant: TenantId,
    actor: UserId,
    prism_id: Uuid,
    version: i32,
    manifest: &str,
    state: &str,
    font_hash: &str,
    media_hash: Option<&str>,
    build_key: Option<&str>,
    engine: &str,
) -> Result<(), BoxError> {
    let mut tx = pool.begin_tenant(tenant, Some(actor)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_artifacts \
           (tenant_id, prism_id, version, state, source_sha256, font_manifest_hash, \
            normalized_media_sha256, build_key, poster_sha256, poster_width, poster_height, \
            engine_fingerprint, attempts, approved_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, \
                 CASE WHEN $4 = 'ready' THEN 'poster-sha' ELSE NULL END, \
                 CASE WHEN $4 = 'ready' THEN 720 ELSE NULL END, \
                 CASE WHEN $4 = 'ready' THEN 405 ELSE NULL END, \
                 $9, 1, CASE WHEN $4 = 'ready' THEN now() ELSE NULL END, now())",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(state)
    .bind(manifest)
    .bind(font_hash)
    .bind(media_hash)
    .bind(build_key)
    .bind(engine)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "fixture helper mirrors stored artifact columns"
)]
async fn upsert_ready_artifact(
    pool: &DbPool,
    tenant: TenantId,
    actor: UserId,
    prism_id: Uuid,
    version: i32,
    manifest: &str,
    font_hash: &str,
    media_hash: &str,
    build_key: &str,
    engine: &str,
) -> Result<(), BoxError> {
    let mut tx = pool.begin_tenant(tenant, Some(actor)).await?;
    sqlx::query(
        "INSERT INTO prism_motion_artifacts \
           (tenant_id, prism_id, version, state, source_sha256, font_manifest_hash, \
            normalized_media_sha256, build_key, poster_sha256, poster_width, poster_height, \
            engine_fingerprint, attempts, approved_at, updated_at) \
         VALUES ($1, $2, $3, 'ready', $4, $5, $6, $7, 'poster-sha', 720, 405, $8, 1, now(), now()) \
         ON CONFLICT (tenant_id, prism_id, version) DO UPDATE SET \
           state = 'ready', source_sha256 = EXCLUDED.source_sha256, \
           font_manifest_hash = EXCLUDED.font_manifest_hash, \
           normalized_media_sha256 = EXCLUDED.normalized_media_sha256, \
           build_key = EXCLUDED.build_key, poster_sha256 = 'poster-sha', \
           poster_width = 720, poster_height = 405, \
           engine_fingerprint = EXCLUDED.engine_fingerprint, error_code = NULL, \
           claimed_at = NULL, attempts = GREATEST(prism_motion_artifacts.attempts, 1), \
           approved_at = COALESCE(prism_motion_artifacts.approved_at, now()), updated_at = now()",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .bind(manifest)
    .bind(font_hash)
    .bind(media_hash)
    .bind(build_key)
    .bind(engine)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn version_source(
    pool: &DbPool,
    tenant: TenantId,
    actor: UserId,
    prism_id: Uuid,
    version: i32,
) -> Result<(String, String, Option<Value>), BoxError> {
    let mut tx = pool.begin_tenant(tenant, Some(actor)).await?;
    let row: (String, String, Option<Value>) = sqlx::query_as(
        "SELECT body_content, content_sha256, design_snapshot_json \
         FROM prism_versions WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(version)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(row)
}

pub(crate) async fn seed_ready_source_artifact(
    pool: &DbPool,
    tenant: TenantId,
    actor: UserId,
    prism_id: Uuid,
    version: i32,
) -> Result<String, BoxError> {
    let (body, manifest, design_snapshot) =
        version_source(pool, tenant, actor, prism_id, version).await?;
    let scene = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 2 })?;
    if !scene.assets.is_empty() {
        return Err("source-only fixture requires a version without assets".into());
    }
    let still_hashes = BTreeMap::new();
    let font = font_manifest_hash();
    let media = motion_media_manifest_sha256(&still_hashes);
    let build = motion_build_key(
        body.as_bytes(),
        &scene.assets,
        &still_hashes,
        &font,
        &motion_design_revision(design_snapshot.as_ref()),
        ENGINE_FINGERPRINT,
    );
    upsert_ready_artifact(
        pool,
        tenant,
        actor,
        prism_id,
        version,
        &manifest,
        &font,
        &media,
        &build,
        ENGINE_FINGERPRINT,
    )
    .await?;
    Ok(build)
}

pub(crate) async fn seed_ready_source_artifacts(
    pool: &DbPool,
    tenant: TenantId,
    actor: UserId,
    prism_id: Uuid,
    versions: i32,
) -> Result<(), BoxError> {
    for version in 1..=versions {
        seed_ready_source_artifact(pool, tenant, actor, prism_id, version).await?;
    }
    Ok(())
}
