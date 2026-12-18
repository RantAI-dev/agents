//! Build Motion v1 from a confirmed storyboard. Only a complete reply that fails validation
//! is eligible for one correction before rendering (§3).

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{PrismId, TenantId, UserId};
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use agents_prompts::{PromptId, prompt};
use agents_storage::ObjectStore;
use chrono::{DateTime, Utc};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::admission::{MotionWriteRequest, MotionWriteTarget, admit_motion_write};
use super::model_call::{CallTurn, JsonCallReply, ProposalLlmConfig, call_json_conversation};
use super::motion_max_schema;
use super::store_version_file_grants;
use super::storyboard_dispatch::{
    AssetMeta, SnapshotError, StoryboardDispatch, load_storyboard_snapshot, normalize_hash,
};
use super::storyboard_media::{StoryboardMediaProof, prepare_storyboard_media, revalidate_assets};
use crate::usage::UsagePurpose;

#[derive(Debug, Clone, Copy)]
pub struct StoryboardClaim {
    pub attempts: i32,
    pub claimed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoryboardRunOutcome {
    Skipped,
    Ready { prism_id: Uuid, version: i32 },
    Failed,
    Superseded,
}

type GenResult<T> = Result<T, &'static str>;

const BUILD_SYSTEM_PROMPT: &str = prompt(PromptId::PrismMotionStoryboardBuild).text;
const BUILD_FAILED_DIAGNOSTIC: &str = "The storyboard draft could not be built.";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn check_scene_assets(
    scene: &agents_motion::schema::Scene,
    meta: &BTreeMap<Uuid, AssetMeta>,
) -> Result<(), &'static str> {
    for asset in &scene.assets {
        let Ok(file_id) = Uuid::parse_str(asset.file_id.trim()) else {
            return Err("asset_unsupported");
        };
        let Some(existing) = meta.get(&file_id) else {
            return Err("asset_unsupported");
        };
        if asset.mime != existing.mime
            || i64::try_from(asset.bytes).ok() != Some(existing.bytes)
            || normalize_hash(&asset.hash).as_deref() != normalize_hash(&existing.sha256).as_deref()
            || i32::try_from(asset.width).ok() != Some(existing.width)
            || i32::try_from(asset.height).ok() != Some(existing.height)
        {
            return Err("asset_unsupported");
        }
    }
    Ok(())
}

/// Replaces every model-supplied asset field with server-derived values before schema validation.
fn normalize_scene_assets(
    root: &mut serde_json::Value,
    snapshot: &StoryboardDispatch,
) -> Result<(), &'static str> {
    let Some(object) = root.as_object_mut() else {
        return Ok(());
    };
    let Some(assets) = object
        .get_mut("assets")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Ok(());
    };
    for entry in assets.iter_mut() {
        let Some(map) = entry.as_object_mut() else {
            continue;
        };
        let raw_file_id = map
            .get("fileId")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let Some(raw_file_id) = raw_file_id else {
            continue;
        };
        let resolved_text = if let Some(asset_id) = snapshot.handles.get(raw_file_id.trim()) {
            asset_id.to_string()
        } else if raw_file_id.trim().starts_with("asset:")
            || raw_file_id.trim().starts_with("icon:")
        {
            return Err("asset_unsupported");
        } else {
            raw_file_id.clone()
        };
        let Ok(file_id) = Uuid::parse_str(resolved_text.trim()) else {
            return Err("asset_unsupported");
        };
        let Some(meta) = snapshot.assets.get(&file_id) else {
            return Err("asset_unsupported");
        };
        let digest = normalize_hash(&meta.sha256).unwrap_or_else(|| meta.sha256.trim().to_owned());
        map.insert(
            "fileId".to_owned(),
            serde_json::Value::String(file_id.to_string()),
        );
        map.insert(
            "hash".to_owned(),
            serde_json::Value::String(format!("sha256:{digest}")),
        );
        map.insert(
            "mime".to_owned(),
            serde_json::Value::String(meta.mime.clone()),
        );
        map.insert(
            "bytes".to_owned(),
            serde_json::Value::from(u64::try_from(meta.bytes).unwrap_or(0)),
        );
        map.insert(
            "width".to_owned(),
            serde_json::Value::from(u32::try_from(meta.width).unwrap_or(0)),
        );
        map.insert(
            "height".to_owned(),
            serde_json::Value::from(u32::try_from(meta.height).unwrap_or(0)),
        );
    }
    Ok(())
}

/// Runs one already-claimed storyboard draft build. The caller owns the claim fence; the final
/// Prism creation transaction rechecks it, so a stale runner can never create a second version.
pub async fn generate_motion_storyboard_claimed(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
) -> GenResult<StoryboardRunOutcome> {
    let store = ObjectStore::from_env().unwrap_or_default();
    generate_motion_storyboard_claimed_with_store(
        &store,
        pool,
        llm,
        tenant,
        user,
        storyboard_id,
        claim,
    )
    .await
}

pub async fn generate_motion_storyboard_claimed_with_store(
    store: &ObjectStore,
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
) -> GenResult<StoryboardRunOutcome> {
    if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).authoring {
        return Ok(StoryboardRunOutcome::Skipped);
    }
    match generate_claimed(store, pool, llm, tenant, user, storyboard_id, claim).await {
        Ok(outcome) => Ok(outcome),
        Err(code) => {
            tracing::warn!(
                tenant_id = %tenant,
                storyboard_id = %storyboard_id,
                error = code,
                "motion storyboard draft build failed"
            );
            mark_failed(
                pool,
                tenant,
                user,
                storyboard_id,
                claim,
                "internal",
                BUILD_FAILED_DIAGNOSTIC,
            )
            .await;
            Ok(StoryboardRunOutcome::Failed)
        }
    }
}

/// Reclaims a stale building claim and runs it again (worker recovery sweep).
pub(crate) async fn recover_motion_storyboard_with_store(
    store: &ObjectStore,
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
) -> GenResult<StoryboardRunOutcome> {
    if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).authoring {
        return Ok(StoryboardRunOutcome::Skipped);
    }
    let claim: Option<(i32, DateTime<Utc>)> = {
        let mut tx = pool
            .begin_tenant(tenant, Some(user))
            .await
            .map_err(|_| "internal")?;
        if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).authoring {
            tx.rollback().await.map_err(|_| "internal")?;
            return Ok(StoryboardRunOutcome::Skipped);
        }
        let claim: Option<(i32, DateTime<Utc>)> = sqlx::query_as(
            "UPDATE prism_motion_storyboards \
             SET state = 'building', attempts = attempts + 1, claimed_at = now(), \
                 error_code = NULL, diagnostics_json = '[]'::jsonb, updated_at = now() \
             WHERE tenant_id = $1 AND id = $2 AND state = 'building' \
               AND attempts < $3 \
               AND (claimed_at IS NULL OR claimed_at < now() - make_interval(secs => $4)) \
             RETURNING attempts, claimed_at",
        )
        .bind(tenant.as_uuid())
        .bind(storyboard_id)
        .bind(super::proposal_generate::PROPOSAL_ATTEMPT_CAP)
        .bind(super::proposal_generate::PROPOSAL_CLAIM_LEASE_SECS)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| "internal")?;
        tx.commit().await.map_err(|_| "internal")?;
        claim
    };
    let Some((attempts, claimed_at)) = claim else {
        return Ok(StoryboardRunOutcome::Skipped);
    };
    generate_motion_storyboard_claimed_with_store(
        store,
        pool,
        llm,
        tenant,
        user,
        storyboard_id,
        StoryboardClaim {
            attempts,
            claimed_at,
        },
    )
    .await
}

async fn mark_failed(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
    code: &str,
    diagnostic: &str,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE prism_motion_storyboards \
         SET state = 'failed', error_code = $3, diagnostics_json = $4, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 \
           AND state = 'building' AND attempts = $5 AND claimed_at = $6",
    )
    .bind(tenant.as_uuid())
    .bind(storyboard_id)
    .bind(code)
    .bind(json!([diagnostic]))
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

async fn generate_claimed(
    store: &ObjectStore,
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
) -> GenResult<StoryboardRunOutcome> {
    let mut repair = None;
    let (snapshot, model, body, scene) = loop {
        // A correction is another disclosure. Check the claim, switches and every grant again.
        let snapshot =
            match load_storyboard_snapshot(pool, store, tenant, user, storyboard_id, claim).await {
                Ok(snapshot) => snapshot,
                Err(SnapshotError::Stale { code, diagnostic }) => {
                    mark_failed(pool, tenant, user, storyboard_id, claim, code, diagnostic).await;
                    return Ok(StoryboardRunOutcome::Failed);
                }
                Err(SnapshotError::Paused) => return Ok(StoryboardRunOutcome::Skipped),
                Err(SnapshotError::Internal) => return Err("internal"),
            };
        let model = snapshot.model.clone().unwrap_or_default();
        let mut turns = vec![
            CallTurn::system(BUILD_SYSTEM_PROMPT),
            CallTurn::user(format!(
                "Build the Motion scene for this confirmed storyboard.\n\n<storyboard_context>\n{}\n</storyboard_context>",
                snapshot.context_text
            )),
        ];
        let correcting = repair.is_some();
        if let Some((reply, diagnostic)) = repair.take() {
            turns.push(CallTurn::assistant(reply));
            turns.push(CallTurn::user(format!(
                "The scene failed validation: {diagnostic}. Return the complete corrected JSON object using the confirmed timing."
            )));
        }
        let (reply, diagnostic) = match call_json_conversation(
            pool,
            llm,
            tenant,
            user,
            UsagePurpose::PrismMotionStoryboard,
            &turns,
            &model,
        )
        .await
        {
            Ok(JsonCallReply::Parsed { value, text }) => {
                let mut value = value;
                let normalized = normalize_scene_assets(&mut value, &snapshot);
                let body = normalized
                    .and_then(|()| serde_json::to_string(&value).map_err(|_| "invalid_json"));
                match body {
                    Ok(body) => match agents_prism::validate_scene(
                        body.as_bytes(),
                        agents_prism::ValidateOptions {
                            max_schema: motion_max_schema(),
                        },
                    ) {
                        Ok(scene) => break (snapshot, model, body, scene),
                        Err(error) => (text, format!("{} at {}", error.code(), error.path())),
                    },
                    Err(code) => (text, format!("{code} at /assets")),
                }
            }
            Ok(JsonCallReply::Invalid { error, text }) => (text, error.diagnostic.to_owned()),
            Err(error) => {
                mark_failed(
                    pool,
                    tenant,
                    user,
                    storyboard_id,
                    claim,
                    error.code,
                    error.diagnostic,
                )
                .await;
                return Ok(StoryboardRunOutcome::Failed);
            }
        };
        if correcting {
            mark_failed(
                pool,
                tenant,
                user,
                storyboard_id,
                claim,
                "motion_invalid",
                &diagnostic,
            )
            .await;
            return Ok(StoryboardRunOutcome::Failed);
        }
        repair = Some((reply, diagnostic));
    };
    if let Err(code) = check_scene_assets(&scene, &snapshot.assets) {
        mark_failed(
            pool,
            tenant,
            user,
            storyboard_id,
            claim,
            "motion_invalid",
            &format!("{code} at /assets"),
        )
        .await;
        return Ok(StoryboardRunOutcome::Failed);
    }
    let media = match prepare_storyboard_media(
        pool,
        store,
        tenant,
        user,
        storyboard_id,
        claim.attempts,
        &body,
        &scene,
        &snapshot.assets,
        snapshot.design_snapshot_json.as_ref(),
    )
    .await
    {
        Ok(media) => media,
        Err(code) => {
            let diagnostic = match code {
                "sandbox_unavailable" => "The preview renderer is unavailable.",
                "asset_unavailable" => "An approved asset is no longer available.",
                _ => BUILD_FAILED_DIAGNOSTIC,
            };
            mark_failed(pool, tenant, user, storyboard_id, claim, code, diagnostic).await;
            return Ok(StoryboardRunOutcome::Failed);
        }
    };
    if let Err(code) = revalidate_assets(pool, tenant, user, &scene, &snapshot.assets).await {
        mark_failed(
            pool,
            tenant,
            user,
            storyboard_id,
            claim,
            if code == "asset_unavailable" {
                "not_found"
            } else {
                code
            },
            "An approved asset is no longer available.",
        )
        .await;
        return Ok(StoryboardRunOutcome::Failed);
    }
    finish_ready(
        pool,
        tenant,
        user,
        storyboard_id,
        claim,
        &snapshot,
        &model,
        &body,
        &scene,
        &media,
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "final write needs the claimed storyboard identity, fence, snapshot, scene body and parsed scene"
)]
async fn finish_ready(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
    snapshot: &StoryboardDispatch,
    model: &str,
    body: &str,
    scene: &agents_motion::schema::Scene,
    media: &StoryboardMediaProof,
) -> GenResult<StoryboardRunOutcome> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| "internal")?;
    let locked: Option<(String, i32, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT state, attempts, claimed_at FROM prism_motion_storyboards \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(storyboard_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let owns_claim = locked.is_some_and(|(state, attempts, claimed_at)| {
        state == "building" && attempts == claim.attempts && claimed_at == Some(claim.claimed_at)
    });
    if !owns_claim {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(StoryboardRunOutcome::Superseded);
    }
    let admitted = match admit_motion_write(
        tx.conn(),
        MotionWriteRequest {
            tenant_id: tenant_uuid,
            actor_user_id: snapshot.owner_user_id,
            capability: super::MotionCapability::Authoring,
            target: MotionWriteTarget::NewPrism,
            body,
            carry_from: None,
        },
    )
    .await
    {
        Ok(admitted) => admitted,
        Err(err) if err.code == agents_kernel::ErrorCode::MotionDisabled => {
            tx.rollback().await.map_err(|_| "internal")?;
            return Ok(StoryboardRunOutcome::Skipped);
        }
        Err(_) => return Err("motion_invalid"),
    };
    let prism_id = Uuid::now_v7();
    let created = Utc::now();
    let entry_file = "motion.json".to_owned();
    let manifest = build_manifest(
        PrismId::from_uuid(prism_id),
        tenant,
        1,
        PrismKind::Motion,
        entry_file.clone(),
        vec![ManifestFileEntry {
            path: entry_file.clone(),
            content_type: "application/json".to_owned(),
            size_bytes: u64::try_from(body.len()).unwrap_or_default(),
            sha256_hex: sha256_hex(body.as_bytes()),
        }],
    )
    .map_err(|_| "internal")?;
    let title: String = snapshot.title.trim().chars().take(200).collect();
    sqlx::query(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, design_system_id, latest_version, \
            created_at, updated_at) \
         VALUES ($1, $2, $3, 'motion', $4, $5, 1, $6, $6)",
    )
    .bind(prism_id)
    .bind(tenant_uuid)
    .bind(snapshot.owner_user_id)
    .bind(title)
    .bind(snapshot.design_system_id)
    .bind(created)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
            body_content, design_snapshot_json, entry_file, language, created_at, model, \
            saved_by_person, validation_status, validation_diagnostics, validation_checked_at, \
            origin) \
         VALUES ($1, $2, $3, 1, $4, $5, $6, $7, $8, NULL, $9, $10, false, 'ok', '[]', now(), 'ai')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .bind(body)
    .bind(snapshot.design_snapshot_json.as_ref())
    .bind(&entry_file)
    .bind(created)
    .bind(model)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    store_version_file_grants(tx.conn(), tenant_uuid, prism_id, 1, &admitted.file_grants)
        .await
        .map_err(|_| "internal")?;
    RbacStore::upsert_resource_grant(
        &mut tx,
        "prism",
        prism_id,
        PrincipalKind::User,
        snapshot.owner_user_id,
        AccessLevel::Admin,
    )
    .await
    .map_err(|_| "internal")?;
    let mut still_hashes = BTreeMap::new();
    for (asset_id, _source_sha, sha, _, _, _) in &media.still_rows {
        still_hashes.insert(asset_id.clone(), sha.clone());
    }
    let font_manifest = agents_motion::font_manifest_hash();
    let media_manifest = agents_prism::motion_media_manifest_sha256(&still_hashes);
    let design_revision =
        agents_prism::motion_design_revision(snapshot.design_snapshot_json.as_ref());
    sqlx::query(
        "INSERT INTO prism_motion_artifacts \
           (tenant_id, prism_id, version, state, source_sha256, build_key, poster_sha256, \
            poster_width, poster_height, engine_fingerprint, attempts, claimed_at, \
            created_at, updated_at, font_manifest_hash, normalized_media_sha256, \
            design_revision, approved_at) \
         VALUES ($1, $2, 1, 'ready', $3, $4, $5, $6, $7, $8, 1, now(), now(), now(), \
                 $9, $10, $11, now())",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(&manifest.content_sha256)
    .bind(&media.build_key)
    .bind(&media.poster_sha256)
    .bind(i64::from(media.poster_width))
    .bind(i64::from(media.poster_height))
    .bind(agents_motion::ENGINE_FINGERPRINT)
    .bind(&font_manifest)
    .bind(&media_manifest)
    .bind(&design_revision)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    for (asset_id, source_sha, sha, width, height, byte_size) in &media.still_rows {
        let _ = (width, height);
        sqlx::query(
            "INSERT INTO prism_motion_stills \
               (tenant_id, prism_id, version, asset_id, source_sha256, sha256, width, height, \
                byte_size, updated_at) \
             VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, now())",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(asset_id)
        .bind(source_sha)
        .bind(sha)
        .bind(width)
        .bind(height)
        .bind(byte_size)
        .execute(tx.conn())
        .await
        .map_err(|_| "internal")?;
    }
    let _ = scene;
    let updated = sqlx::query(
        "UPDATE prism_motion_storyboards \
         SET state = 'ready', created_prism_id = $3, created_version = 1, \
             error_code = NULL, diagnostics_json = '[]'::jsonb, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 \
           AND state = 'building' AND attempts = $4 AND claimed_at = $5",
    )
    .bind(tenant_uuid)
    .bind(storyboard_id)
    .bind(prism_id)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?
    .rows_affected();
    if updated != 1 {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(StoryboardRunOutcome::Superseded);
    }
    tx.commit().await.map_err(|_| "internal")?;
    Ok(StoryboardRunOutcome::Ready {
        prism_id,
        version: 1,
    })
}
