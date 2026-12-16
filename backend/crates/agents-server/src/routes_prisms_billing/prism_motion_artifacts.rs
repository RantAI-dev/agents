//! Idempotent post-commit production of Motion stills and poster (§7.5, §7.6).
//!
//! The work is detached from the save response. A failed or unavailable child is recorded as
//! `failed`/`unavailable` and never as `ready`.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_kernel::{ErrorCode, TenantId};
use agents_motion::Stills;
use agents_prism::{motion_poster_object_key, motion_still_object_key, scene_build_key};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::prism_motion_render::{RenderFailure, render_prepare};
use crate::AppState;

fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn normalize_declared_hash(raw: &str) -> Option<String> {
    let body = raw.strip_prefix("sha256:").unwrap_or(raw);
    (body.len() == 64 && body.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| body.to_ascii_lowercase())
}

fn poster_dimensions(width: i64, height: i64) -> Option<(u32, u32)> {
    match (width, height) {
        (1920, 1080) => Some((1280, 720)),
        (1080, 1920) => Some((720, 1280)),
        (1080, 1080) => Some((720, 720)),
        _ => None,
    }
}

struct StoredSource {
    object_key: String,
    mime: String,
    byte_size: i64,
}

async fn load_asset_sources(
    pool: &DbPool,
    state: &AppState,
    tenant: Uuid,
    scene: &agents_motion::schema::Scene,
) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    if scene.assets.is_empty() {
        return Ok(Vec::new());
    }
    let mut stored = Vec::with_capacity(scene.assets.len());
    {
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| "internal")?;
        for asset in &scene.assets {
            let file_id = Uuid::parse_str(asset.file_id.trim()).map_err(|_| "asset_unavailable")?;
            let chat_row: Option<(String, String, i64)> = sqlx::query_as(
                "SELECT object_key, mime_type, byte_size FROM chat_attachments \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(tenant)
            .bind(file_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| "internal")?;
            let row = if let Some((object_key, mime, byte_size)) = chat_row {
                StoredSource {
                    object_key,
                    mime,
                    byte_size,
                }
            } else {
                let project_row: Option<(String, String, i64)> = sqlx::query_as(
                    "SELECT object_key, content_type, size_bytes FROM project_files \
                     WHERE tenant_id = $1 AND id = $2",
                )
                .bind(tenant)
                .bind(file_id)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| "internal")?;
                let Some((object_key, mime, byte_size)) = project_row else {
                    return Err("asset_unavailable");
                };
                StoredSource {
                    object_key,
                    mime,
                    byte_size,
                }
            };
            stored.push(row);
        }
        tx.commit().await.map_err(|_| "internal")?;
    }
    let mut out = Vec::with_capacity(scene.assets.len());
    for (asset, source) in scene.assets.iter().zip(stored) {
        if source.mime != asset.mime {
            return Err("asset_unavailable");
        }
        if source.byte_size < 0 || u64::try_from(source.byte_size).ok() != Some(asset.bytes) {
            return Err("asset_unavailable");
        }
        let expected = normalize_declared_hash(&asset.hash).ok_or("asset_unavailable")?;
        let bytes = state.storage.get(&source.object_key).await.map_err(|err| {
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

async fn mark_failure(pool: &DbPool, tenant: Uuid, prism_id: Uuid, version: i32, code: &str) {
    let state_name = if code == "sandbox_unavailable" {
        "unavailable"
    } else {
        "failed"
    };
    let Ok(mut tx) = pool.begin_tenant(TenantId::from_uuid(tenant), None).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE prism_motion_artifacts \
         SET state = $4, error_code = $5, poster_sha256 = NULL, poster_width = NULL, \
             poster_height = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(state_name)
    .bind(code)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

/// Renders and stores one version's poster/stills. Repeated calls are idempotent and skip a
/// ready artifact for the same source and engine.
pub(crate) async fn render_motion_artifacts(
    state: &AppState,
    tenant: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<(), &'static str> {
    let Some(pool) = state.db.as_ref() else {
        return Err("unavailable");
    };
    type VersionRow = (String, String, Option<Value>, String);
    let (_kind, body, design_snapshot, _content_sha): VersionRow = {
        let mut tx = pool
            .begin_tenant(TenantId::from_uuid(tenant), None)
            .await
            .map_err(|_| "internal")?;
        let row: Option<VersionRow> = sqlx::query_as(
            "SELECT p.kind, v.body_content, v.design_snapshot_json, v.content_sha256 \
             FROM prisms p \
             JOIN prism_versions v ON v.tenant_id = p.tenant_id AND v.prism_id = p.id \
               AND v.version = $3 \
             WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| "internal")?;
        let Some(row) = row else {
            tx.commit().await.map_err(|_| "internal")?;
            return Ok(());
        };
        if row.0 != "motion" {
            tx.commit().await.map_err(|_| "internal")?;
            return Ok(());
        }
        let claim_sha = row.3.clone();
        // Claim only when there is no ready artifact for the same source+engine and no fresh
        // concurrent render already running. The advisory lock serializes duplicate schedules.
        let lock_key = format!("motion-artifacts:{tenant}:{prism_id}:{version}");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(&lock_key)
            .execute(tx.conn())
            .await
            .map_err(|_| "internal")?;
        let existing: Option<(
            String,
            String,
            String,
            Option<chrono::DateTime<chrono::Utc>>,
        )> = sqlx::query_as(
            "SELECT state, source_sha256, engine_fingerprint, claimed_at \
                 FROM prism_motion_artifacts \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 FOR UPDATE",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| "internal")?;
        let now = chrono::Utc::now();
        let fresh_render = existing
            .as_ref()
            .is_some_and(|(state_name, _, _, claimed_at)| {
                state_name == "rendering"
                    && claimed_at.is_some_and(|at| {
                        now.signed_duration_since(at) < chrono::Duration::minutes(15)
                    })
            });
        let ready_same = existing
            .as_ref()
            .is_some_and(|(state_name, source, engine, _)| {
                state_name == "ready"
                    && *source == claim_sha
                    && *engine == agents_motion::ENGINE_FINGERPRINT
            });
        if fresh_render || ready_same {
            tx.commit().await.map_err(|_| "internal")?;
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO prism_motion_artifacts \
               (tenant_id, prism_id, version, state, source_sha256, engine_fingerprint, \
                attempts, claimed_at, updated_at) \
             VALUES ($1, $2, $3, 'rendering', $4, $5, 1, now(), now()) \
             ON CONFLICT (tenant_id, prism_id, version) DO UPDATE SET \
               state = 'rendering', source_sha256 = EXCLUDED.source_sha256, \
               engine_fingerprint = EXCLUDED.engine_fingerprint, \
               attempts = prism_motion_artifacts.attempts + 1, \
               claimed_at = now(), error_code = NULL, updated_at = now()",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(version)
        .bind(&claim_sha)
        .bind(agents_motion::ENGINE_FINGERPRINT)
        .execute(tx.conn())
        .await
        .map_err(|_| "internal")?;
        tx.commit().await.map_err(|_| "internal")?;
        row
    };
    let options = agents_prism::ValidateOptions { max_schema: 2 };
    let scene = match agents_prism::validate_scene(body.as_bytes(), options) {
        Ok(scene) => scene,
        Err(_) => {
            mark_failure(pool, tenant, prism_id, version, "motion_invalid").await;
            return Err("motion_invalid");
        }
    };
    let Some((poster_width, poster_height)) = poster_dimensions(scene.width, scene.height) else {
        mark_failure(pool, tenant, prism_id, version, "invalid_render_target").await;
        return Err("invalid_render_target");
    };
    let sources = match load_asset_sources(pool, state, tenant, &scene).await {
        Ok(sources) => sources,
        Err(code) => {
            mark_failure(pool, tenant, prism_id, version, code).await;
            return Err(code);
        }
    };
    let prepared = match render_prepare(body.as_bytes(), &sources).await {
        Ok(prepared) => prepared,
        Err(RenderFailure { code }) => {
            mark_failure(pool, tenant, prism_id, version, code).await;
            return Err(code);
        }
    };
    if prepared.stills.len() != scene.assets.len() {
        mark_failure(pool, tenant, prism_id, version, "verify_failed").await;
        return Err("verify_failed");
    }
    let mut check_stills = Stills::new();
    let mut still_hashes = BTreeMap::new();
    let mut still_rows = Vec::new();
    for (asset, normalized) in scene.assets.iter().zip(prepared.stills.iter()) {
        if normalized.asset_id != asset.id {
            mark_failure(pool, tenant, prism_id, version, "verify_failed").await;
            return Err("verify_failed");
        }
        if check_stills
            .insert_png(&asset.id, &normalized.png, asset.width, asset.height)
            .is_err()
        {
            mark_failure(pool, tenant, prism_id, version, "asset_unavailable").await;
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
        mark_failure(pool, tenant, prism_id, version, "verify_failed").await;
        return Err("verify_failed");
    }
    let poster_sha = sha256_bytes_hex(&prepared.poster);
    let tenant_text = tenant.to_string();
    for (_, _, sha, png) in &still_rows {
        if state
            .storage
            .put(
                &motion_still_object_key(&tenant_text, sha),
                png,
                "image/png",
            )
            .await
            .is_err()
        {
            mark_failure(pool, tenant, prism_id, version, "internal").await;
            return Err("internal");
        }
    }
    if state
        .storage
        .put(
            &motion_poster_object_key(&tenant_text, &poster_sha),
            &prepared.poster,
            "image/png",
        )
        .await
        .is_err()
    {
        mark_failure(pool, tenant, prism_id, version, "internal").await;
        return Err("internal");
    }
    let build_key = scene_build_key(
        &scene,
        body.as_bytes(),
        &still_hashes,
        design_snapshot.as_ref(),
    );
    let mut tx = pool
        .begin_tenant(TenantId::from_uuid(tenant), None)
        .await
        .map_err(|_| "internal")?;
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
        .bind(tenant)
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
    sqlx::query(
        "UPDATE prism_motion_artifacts \
         SET state = 'ready', build_key = $4, poster_sha256 = $5, poster_width = $6, \
             poster_height = $7, error_code = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(version)
    .bind(&build_key)
    .bind(&poster_sha)
    .bind(i64::from(poster_width))
    .bind(i64::from(poster_height))
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    tx.commit().await.map_err(|_| "internal")?;
    Ok(())
}
