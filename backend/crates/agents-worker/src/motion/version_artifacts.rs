//! Version artifact rendering: saved-build identity claim, fenced poster/still publication.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_motion::Stills;
use agents_prism::{
    motion_build_key, motion_design_revision, motion_media_manifest_sha256,
    motion_poster_object_key, motion_still_object_key,
};
use agents_storage::ObjectStore;
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::artifacts::{
    ARTIFACT_ATTEMPT_CAP, ARTIFACT_CLAIM_LEASE_SECS, ARTIFACT_RETRY_BACKOFF_SECS, ArtifactFiles,
    RenderClaim, RenderOutcome, load_asset_sources, poster_dimensions, sha256_bytes_hex,
};
use super::render::{RenderFailure, render_prepare};

async fn mark_identity_unavailable(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
    code: &str,
) {
    let _ = sqlx::query(
        "UPDATE prism_motion_artifacts          SET state = 'unavailable', error_code = $4, updated_at = now()          WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .bind(code)
    .execute(conn)
    .await;
}

/// Atomically claims the right to render one version. Revalidates the saved immutable identity
/// before any work; a known unavailable/mismatched build never falls back to the running engine.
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
    type VersionRow = (String, String, String, Option<Value>);
    let version_row: Option<VersionRow> = sqlx::query_as(
        "SELECT p.kind, v.body_content, v.content_sha256, v.design_snapshot_json          FROM prisms p          JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
           AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let Some((kind, body, source_sha, design_snapshot)) = version_row else {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    };
    if kind != "motion" {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    }
    let design_revision = motion_design_revision(design_snapshot.as_ref());
    let current_font = agents_motion::font_manifest_hash();
    let Some(row) =
        super::identity::load_artifact_for_claim(tx.conn(), tenant_uuid, prism_id, version)
            .await
            .map_err(|_| "internal")?
    else {
        // Legacy versions with no persisted identity stay explicitly unavailable; the running
        // engine is never promoted into a saved build identity.
        let _ = sqlx::query(
            "INSERT INTO prism_motion_artifacts \
               (tenant_id, prism_id, version, state, source_sha256, engine_fingerprint, \
                font_manifest_hash, design_revision, error_code, attempts, created_at, updated_at) \
             VALUES ($1, $2, $3, 'unavailable', $4, '', '', $5, $6, 0, now(), now()) \
             ON CONFLICT (tenant_id, prism_id, version) DO NOTHING",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(version)
        .bind(&source_sha)
        .bind(&design_revision)
        .bind(super::identity::IDENTITY_UNAVAILABLE_CODE)
        .execute(tx.conn())
        .await;
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    };
    let still_hashes =
        super::identity::load_still_hashes(tx.conn(), tenant_uuid, prism_id, version)
            .await
            .map_err(|_| "internal")?;
    let media_manifest = motion_media_manifest_sha256(&still_hashes);
    let saved_engine = row.engine_fingerprint.trim().to_owned();
    if saved_engine.is_empty() {
        mark_identity_unavailable(
            tx.conn(),
            tenant_uuid,
            prism_id,
            version,
            super::identity::IDENTITY_UNAVAILABLE_CODE,
        )
        .await;
        tx.commit().await.map_err(|_| "internal")?;
        return Err("identity_unavailable");
    }
    let font_manifest = if row.font_manifest_hash.trim().is_empty() {
        if saved_engine == agents_motion::ENGINE_FINGERPRINT || row.state == "ready" {
            current_font
        } else {
            mark_identity_unavailable(
                tx.conn(),
                tenant_uuid,
                prism_id,
                version,
                super::identity::IDENTITY_UNAVAILABLE_CODE,
            )
            .await;
            tx.commit().await.map_err(|_| "internal")?;
            return Err("identity_unavailable");
        }
    } else if super::identity::is_sha256_hex(row.font_manifest_hash.trim()) {
        row.font_manifest_hash.trim().to_owned()
    } else {
        mark_identity_unavailable(
            tx.conn(),
            tenant_uuid,
            prism_id,
            version,
            super::identity::IDENTITY_UNAVAILABLE_CODE,
        )
        .await;
        tx.commit().await.map_err(|_| "internal")?;
        return Err("identity_unavailable");
    };
    let saved_design = if row.design_revision.trim().is_empty() {
        design_revision.clone()
    } else {
        row.design_revision.trim().to_owned()
    };
    if saved_design != design_revision {
        mark_identity_unavailable(
            tx.conn(),
            tenant_uuid,
            prism_id,
            version,
            super::identity::IDENTITY_UNAVAILABLE_CODE,
        )
        .await;
        tx.commit().await.map_err(|_| "internal")?;
        return Err("identity_unavailable");
    }
    let source_changed = row.source_sha256 != source_sha;
    if row.state == "ready" && !source_changed {
        let scene = agents_prism::validate_scene(
            body.as_bytes(),
            agents_prism::ValidateOptions { max_schema: 2 },
        )
        .ok();
        if let Some(check) = super::identity::check_ready_artifact(
            &row,
            &body,
            &source_sha,
            scene.as_ref(),
            &still_hashes,
            &design_revision,
            &media_manifest,
        ) {
            if check.legacy_recovered {
                let _ = sqlx::query(
                    "UPDATE prism_motion_artifacts \
                     SET font_manifest_hash = CASE WHEN font_manifest_hash = '' THEN $5 \
                                                   ELSE font_manifest_hash END, \
                         normalized_media_sha256 = COALESCE(normalized_media_sha256, $6), \
                         design_revision = CASE WHEN design_revision = '' THEN $7 \
                                                ELSE design_revision END, \
                         approved_at = COALESCE(approved_at, updated_at) \
                     WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND state = 'ready'",
                )
                .bind(tenant_uuid)
                .bind(prism_id)
                .bind(version)
                .bind(&check.font)
                .bind(&media_manifest)
                .bind(&check.design)
                .execute(tx.conn())
                .await;
            }
            tx.commit().await.map_err(|_| "internal")?;
            return Ok(None);
        }
        mark_identity_unavailable(
            tx.conn(),
            tenant_uuid,
            prism_id,
            version,
            super::identity::IDENTITY_UNAVAILABLE_CODE,
        )
        .await;
        tx.commit().await.map_err(|_| "internal")?;
        return Err("identity_unavailable");
    }
    let now = Utc::now();
    let lease_ok = row.state == "rendering"
        && row
            .claimed_at
            .is_none_or(|at| at < now - Duration::seconds(ARTIFACT_CLAIM_LEASE_SECS));
    let backoff_ok = matches!(row.state.as_str(), "failed" | "unavailable")
        && row.attempts < ARTIFACT_ATTEMPT_CAP
        && row.updated_at < now - Duration::seconds(ARTIFACT_RETRY_BACKOFF_SECS)
        && row.error_code.as_deref() != Some(super::identity::IDENTITY_UNAVAILABLE_CODE);
    if !(source_changed || row.state == "pending" || lease_ok || backoff_ok) {
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    }
    let attempts = if source_changed {
        1
    } else {
        row.attempts.saturating_add(1)
    };
    let clear_proof = source_changed || row.state == "ready";
    let updated: Option<(i32, DateTime<Utc>)> = sqlx::query_as(
        "UPDATE prism_motion_artifacts \
         SET state = 'rendering', source_sha256 = $4, engine_fingerprint = $5, \
             font_manifest_hash = $6, design_revision = $7, \
             build_key = CASE WHEN $8 THEN NULL ELSE build_key END, \
             poster_sha256 = CASE WHEN $8 THEN NULL ELSE poster_sha256 END, \
             poster_width = CASE WHEN $8 THEN NULL ELSE poster_width END, \
             poster_height = CASE WHEN $8 THEN NULL ELSE poster_height END, \
             normalized_media_sha256 = CASE WHEN $8 THEN NULL ELSE normalized_media_sha256 END, \
             approved_at = CASE WHEN $8 THEN NULL ELSE approved_at END, \
             attempts = $9, claimed_at = now(), error_code = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
         RETURNING attempts, claimed_at",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(version)
    .bind(&source_sha)
    .bind(&saved_engine)
    .bind(&font_manifest)
    .bind(&design_revision)
    .bind(clear_proof)
    .bind(attempts)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    tx.commit().await.map_err(|_| "internal")?;
    Ok(updated.map(|(attempts, claimed_at)| RenderClaim {
        attempts,
        claimed_at,
        engine_fingerprint: saved_engine,
        font_manifest_hash: font_manifest,
        design_revision,
    }))
}

async fn mark_failure(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    prism_id: Uuid,
    version: i32,
    claim: RenderClaim,
    code: &str,
) {
    let state_name = if matches!(
        code,
        "sandbox_unavailable" | "asset_unavailable" | "timeout"
    ) {
        "unavailable"
    } else {
        "failed"
    };
    let recovery_key = super::rearm::artifact_availability(
        pool,
        store,
        tenant,
        prism_id,
        version,
        &claim.engine_fingerprint,
    )
    .await
    .ok()
    .map(|availability| availability.key);
    let Ok(mut tx) = pool.begin_tenant(tenant, None).await else {
        return;
    };
    // Keep the last verified proof (poster/build key) while an unavailable or failed cut retries.
    let _ = sqlx::query(
        "UPDATE prism_motion_artifacts \
         SET state = $6, error_code = $7, updated_at = now(), \
             recovery_key = COALESCE($8, recovery_key) \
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
    .bind(recovery_key)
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
    let (_kind, body, _design_snapshot, _content_sha): VersionRow = {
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
            mark_failure(
                pool,
                store,
                tenant,
                prism_id,
                version,
                claim,
                "motion_invalid",
            )
            .await;
            return Err("motion_invalid");
        }
    };
    let Some((poster_width, poster_height)) = poster_dimensions(scene.width, scene.height) else {
        mark_failure(
            pool,
            store,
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
            mark_failure(pool, store, tenant, prism_id, version, claim, code).await;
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
            mark_failure(pool, store, tenant, prism_id, version, claim, code).await;
            return Err(code);
        }
    };
    if prepared.stills.len() != scene.assets.len() {
        mark_failure(
            pool,
            store,
            tenant,
            prism_id,
            version,
            claim,
            "verify_failed",
        )
        .await;
        return Err("verify_failed");
    }
    let mut check_stills = Stills::new();
    let mut still_hashes = BTreeMap::new();
    let mut still_rows = Vec::new();
    for (asset, normalized) in scene.assets.iter().zip(prepared.stills.iter()) {
        if normalized.asset_id != asset.id {
            mark_failure(
                pool,
                store,
                tenant,
                prism_id,
                version,
                claim,
                "verify_failed",
            )
            .await;
            return Err("verify_failed");
        }
        if check_stills
            .insert_png(&asset.id, &normalized.png, asset.width, asset.height)
            .is_err()
        {
            mark_failure(
                pool,
                store,
                tenant,
                prism_id,
                version,
                claim,
                "asset_unavailable",
            )
            .await;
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
        mark_failure(
            pool,
            store,
            tenant,
            prism_id,
            version,
            claim,
            "verify_failed",
        )
        .await;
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
            mark_failure(pool, store, tenant, prism_id, version, claim, "internal").await;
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
        mark_failure(pool, store, tenant, prism_id, version, claim, "internal").await;
        return Err("internal");
    }
    let normalized_media = motion_media_manifest_sha256(&still_hashes);
    let build_key = motion_build_key(
        body.as_bytes(),
        &scene.assets,
        &still_hashes,
        &claim.font_manifest_hash,
        &claim.design_revision,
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
             approved_at = now(), error_code = NULL, updated_at = now(), design_revision = $13 \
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
    .bind(&claim.font_manifest_hash)
    .bind(&normalized_media)
    .bind(&claim.engine_fingerprint)
    .bind(&claim.design_revision)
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
