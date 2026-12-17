//! Bounded re-arm of exhausted Motion version artifacts (re-audit N09).
//!
//! Ordinary automatic rendering attempts stop after three failures with backoff. This module
//! observes whether a transiently unavailable saved build can run again (its retained image is
//! configured, its frozen assets are available, or another verified artifact for that saved engine
//! exists) and re-arms the row at most once per distinct availability key. The last proof and build
//! identity stay untouched, and permanently `identity_unavailable` rows are never re-armed.

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_storage::ObjectStore;
use uuid::Uuid;

use super::artifacts::{ARTIFACT_ATTEMPT_CAP, ArtifactFiles, load_asset_sources};
use super::render::renderer_availability;
use crate::WorkerError;

#[derive(Debug)]
pub(crate) struct Availability {
    pub(crate) key: String,
    pub(crate) renderable: bool,
    pub(crate) peer_ready: bool,
}

async fn peer_ready(
    pool: &DbPool,
    tenant: TenantId,
    prism_id: Uuid,
    version: i32,
    engine: &str,
) -> Result<bool, &'static str> {
    let mut tx = pool
        .begin_tenant(tenant, None)
        .await
        .map_err(|_| "internal")?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS ( \
           SELECT 1 FROM prism_motion_artifacts r \
           JOIN prism_versions rv ON rv.tenant_id = r.tenant_id \
             AND rv.prism_id = r.prism_id AND rv.version = r.version \
           JOIN prisms rp ON rp.tenant_id = r.tenant_id AND rp.id = r.prism_id \
             AND rp.deleted_at IS NULL \
           WHERE r.tenant_id = $1 AND r.engine_fingerprint = $2 AND r.state = 'ready' \
             AND r.source_sha256 = rv.content_sha256 \
             AND NOT (r.prism_id = $3 AND r.version = $4) \
         )",
    )
    .bind(tenant.as_uuid())
    .bind(engine)
    .bind(prism_id)
    .bind(version)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| "internal")?;
    tx.commit().await.map_err(|_| "internal")?;
    Ok(exists)
}

/// Computes the current availability key for one version's saved build. The key includes the
/// configured renderer route, frozen asset availability and whether a verified peer artifact for
/// the same saved engine is ready; none of these is inferred from the running engine.
pub(crate) async fn artifact_availability(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    prism_id: Uuid,
    version: i32,
    saved_engine: &str,
) -> Result<Availability, &'static str> {
    let engine = saved_engine.trim();
    if engine.is_empty() {
        return Err("identity_unavailable");
    }
    let body: Option<String> = {
        let mut tx = pool
            .begin_tenant(tenant, None)
            .await
            .map_err(|_| "internal")?;
        let row: Option<String> = sqlx::query_scalar(
            "SELECT v.body_content FROM prism_versions v \
             JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
             WHERE v.tenant_id = $1 AND v.prism_id = $2 AND v.version = $3 \
               AND p.kind = 'motion' AND p.deleted_at IS NULL",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| "internal")?;
        tx.commit().await.map_err(|_| "internal")?;
        row
    };
    let Some(body) = body else {
        return Err("not_found");
    };
    let scene = agents_prism::validate_scene(
        body.as_bytes(),
        agents_prism::ValidateOptions { max_schema: 2 },
    )
    .map_err(|_| "motion_invalid")?;
    let (engine_available, engine_key) = renderer_availability(engine);
    let (assets_key, assets_ok) = if scene.assets.is_empty() {
        ("none".to_owned(), true)
    } else {
        match load_asset_sources(
            pool,
            store,
            tenant,
            &scene,
            ArtifactFiles::Version { prism_id, version },
        )
        .await
        {
            Ok(_) => ("ok".to_owned(), true),
            Err(code) => (format!("unavailable:{code}"), false),
        }
    };
    let peer = peer_ready(pool, tenant, prism_id, version, engine).await?;
    let key = format!(
        "engine={engine_key};assets={assets_key};peer={}",
        if peer { 1 } else { 0 }
    );
    Ok(Availability {
        key,
        renderable: engine_available && assets_ok,
        peer_ready: peer,
    })
}

/// Re-arms exhausted transient-unavailable rows whose availability key changed. Each successful
/// update is atomic and conditioned on the row still being exhausted and its key still differing,
/// so concurrent sweeps recover it once. Returns the rows that were re-armed for rendering.
///
/// # Errors
/// Returns a database error when candidate selection or the conditional update fails.
pub async fn rearm_unavailable_artifacts(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<(Uuid, i32)>, WorkerError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<(Uuid, i32, String, String)> = {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let rows = sqlx::query_as(
            "SELECT a.prism_id, a.version, a.engine_fingerprint, a.recovery_key \
             FROM prism_motion_artifacts a \
             JOIN prism_versions v ON v.tenant_id = a.tenant_id \
               AND v.prism_id = a.prism_id AND v.version = a.version \
             JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
             WHERE a.tenant_id = $1 AND p.kind = 'motion' AND p.deleted_at IS NULL \
               AND a.state = 'unavailable' AND a.attempts >= $2 \
               AND a.error_code IN ('sandbox_unavailable', 'asset_unavailable', 'timeout') \
             ORDER BY a.updated_at ASC, a.prism_id ASC, a.version ASC \
             LIMIT $3",
        )
        .bind(tenant.as_uuid())
        .bind(ARTIFACT_ATTEMPT_CAP)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .fetch_all(tx.conn())
        .await?;
        tx.commit().await?;
        rows
    };
    let mut rearmed = Vec::new();
    for (prism_id, version, engine, stored_key) in rows {
        let Ok(availability) =
            artifact_availability(pool, store, tenant, prism_id, version, &engine).await
        else {
            continue;
        };
        if !availability.renderable || stored_key == availability.key {
            continue;
        }
        // Legacy rows have no recorded baseline; only verified availability may re-arm them.
        if stored_key.is_empty() && !availability.peer_ready {
            continue;
        }
        let updated = {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let result = sqlx::query(
                "UPDATE prism_motion_artifacts \
                 SET state = 'pending', attempts = 0, error_code = NULL, claimed_at = NULL, \
                     updated_at = now(), recovery_key = $4, \
                     recovery_generation = recovery_generation + 1 \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
                   AND state = 'unavailable' AND attempts >= $5 \
                   AND error_code IN ('sandbox_unavailable', 'asset_unavailable', 'timeout') \
                   AND COALESCE(error_code, '') <> 'identity_unavailable' \
                   AND recovery_key IS DISTINCT FROM $4",
            )
            .bind(tenant.as_uuid())
            .bind(prism_id)
            .bind(version)
            .bind(&availability.key)
            .bind(ARTIFACT_ATTEMPT_CAP)
            .execute(tx.conn())
            .await?
            .rows_affected();
            tx.commit().await?;
            result
        };
        if updated == 1 {
            rearmed.push((prism_id, version));
        }
    }
    Ok(rearmed)
}
