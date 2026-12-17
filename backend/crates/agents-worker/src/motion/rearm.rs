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
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::artifacts::{ARTIFACT_ATTEMPT_CAP, ArtifactFiles, load_asset_sources};
use super::render::renderer_availability;
use crate::WorkerError;

/// The checked row must still be the same exhausted, unavailable candidate observed by SELECT.
/// Parameter positions are shared by both conditional updates so a changed row is never clobbered.
const RETAINED_CANDIDATE_GUARD: &str = "state = 'unavailable' AND attempts = $4 \
    AND error_code IS NOT DISTINCT FROM $5 \
    AND recovery_key = $6 AND recovery_generation = $7 \
    AND engine_fingerprint = $8 AND updated_at = $9";

#[derive(Debug, sqlx::FromRow)]
struct RearmCandidate {
    prism_id: Uuid,
    version: i32,
    attempts: i32,
    error_code: Option<String>,
    recovery_key: String,
    recovery_generation: i32,
    engine_fingerprint: String,
    updated_at: DateTime<Utc>,
}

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

/// Re-arms exhausted transient-unavailable rows whose availability key changed. Every checked
/// candidate advances to the back of the `updated_at` order, including unchanged, errored and
/// unrenderable rows, so a bounded sweep cannot starve later restorations. Each successful re-arm
/// is atomic and conditioned on the observed row generation and values, so concurrent sweeps
/// recover it once and changed rows are never overwritten. Returns the rows re-armed for rendering.
///
/// # Errors
/// Returns a database error when candidate selection or a conditional update fails.
pub async fn rearm_unavailable_artifacts(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    limit: usize,
) -> Result<Vec<(Uuid, i32)>, WorkerError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let rows: Vec<RearmCandidate> = {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let rows = sqlx::query_as(
            "SELECT a.prism_id, a.version, a.attempts, a.error_code, a.recovery_key, \
                    a.recovery_generation, a.engine_fingerprint, a.updated_at \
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
    for candidate in rows {
        let availability = artifact_availability(
            pool,
            store,
            tenant,
            candidate.prism_id,
            candidate.version,
            &candidate.engine_fingerprint,
        )
        .await;
        let Ok(availability) = availability else {
            rotate_checked(pool, tenant, &candidate).await?;
            continue;
        };
        if !availability.renderable {
            rotate_checked(pool, tenant, &candidate).await?;
            continue;
        }
        // Legacy rows have no recorded baseline; only verified availability may re-arm them.
        if candidate.recovery_key.is_empty() && !availability.peer_ready {
            rotate_checked(pool, tenant, &candidate).await?;
            continue;
        }
        let updated = {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let sql = format!(
                "UPDATE prism_motion_artifacts \
                 SET state = 'pending', attempts = 0, error_code = NULL, claimed_at = NULL, \
                     updated_at = now(), recovery_key = $10, \
                     recovery_generation = recovery_generation + 1 \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
                   AND {RETAINED_CANDIDATE_GUARD} \
                   AND recovery_key IS DISTINCT FROM $10"
            );
            let result = sqlx::query(&sql)
                .bind(tenant.as_uuid())
                .bind(candidate.prism_id)
                .bind(candidate.version)
                .bind(candidate.attempts)
                .bind(candidate.error_code.as_deref())
                .bind(&candidate.recovery_key)
                .bind(candidate.recovery_generation)
                .bind(&candidate.engine_fingerprint)
                .bind(candidate.updated_at)
                .bind(&availability.key)
                .execute(tx.conn())
                .await?
                .rows_affected();
            tx.commit().await?;
            result
        };
        if updated == 1 {
            rearmed.push((candidate.prism_id, candidate.version));
        } else {
            // Key unchanged or the row changed concurrently: still advance an unchanged row.
            rotate_checked(pool, tenant, &candidate).await?;
        }
    }
    Ok(rearmed)
}

/// Moves one checked candidate behind all older rows under an optimistic guard on the observed
/// values, so concurrent writers and rotations are never overwritten.
async fn rotate_checked(
    pool: &DbPool,
    tenant: TenantId,
    candidate: &RearmCandidate,
) -> Result<(), WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let sql = format!(
        "UPDATE prism_motion_artifacts \
         SET updated_at = GREATEST(now(), updated_at + interval '1 microsecond') \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
           AND {RETAINED_CANDIDATE_GUARD}"
    );
    sqlx::query(&sql)
        .bind(tenant.as_uuid())
        .bind(candidate.prism_id)
        .bind(candidate.version)
        .bind(candidate.attempts)
        .bind(candidate.error_code.as_deref())
        .bind(&candidate.recovery_key)
        .bind(candidate.recovery_generation)
        .bind(&candidate.engine_fingerprint)
        .bind(candidate.updated_at)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(())
}
