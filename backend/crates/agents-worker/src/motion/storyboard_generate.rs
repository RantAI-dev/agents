//! Create draft generation for Motion storyboards: one bounded model call turns the confirmed
//! storyboard into validated schema-1 scene JSON and creates Motion v1 (§3).

use std::collections::{BTreeMap, BTreeSet};

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{PrismId, TenantId, UserId};
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use agents_prompts::{PromptId, prompt};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use super::model_call::ProposalLlmConfig;
use super::motion_max_schema;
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

#[derive(Debug, sqlx::FromRow)]
struct StoryboardWork {
    owner_user_id: Uuid,
    title: String,
    shots_json: Value,
    audio_json: Value,
    assumptions_json: Value,
    design_system_id: Option<Uuid>,
    design_snapshot_json: Option<Value>,
    model: Option<String>,
    state: String,
    attempts: i32,
    claimed_at: Option<DateTime<Utc>>,
}

#[derive(Debug)]
struct AssetMeta {
    filename: String,
    mime: String,
    bytes: i64,
    sha256: String,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn normalize_hash(raw: &str) -> Option<String> {
    let value = raw.trim().strip_prefix("sha256:").unwrap_or(raw.trim());
    (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| value.to_ascii_lowercase())
}

fn storyboard_file_ids(shots: &Value, audio: &Value) -> BTreeSet<Uuid> {
    let mut out = BTreeSet::new();
    if let Some(items) = shots.as_array() {
        for shot in items {
            if let Some(refs) = shot.get("assetRefs").and_then(Value::as_array) {
                for value in refs {
                    if let Some(id) = value.as_str().and_then(|text| Uuid::parse_str(text).ok()) {
                        out.insert(id);
                    }
                }
            }
        }
    }
    if audio.get("choice").and_then(Value::as_str) == Some("licensed")
        && let Some(id) = audio
            .get("fileId")
            .and_then(Value::as_str)
            .and_then(|text| Uuid::parse_str(text).ok())
    {
        out.insert(id);
    }
    out
}

async fn load_asset_meta(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    ids: &BTreeSet<Uuid>,
) -> Result<BTreeMap<Uuid, AssetMeta>, &'static str> {
    let wanted: Vec<Uuid> = ids.iter().copied().collect();
    let rows: Vec<(Uuid, String, String, i64, String)> = sqlx::query_as(
        "SELECT id, filename, mime_type, byte_size, sha256 FROM chat_attachments \
         WHERE tenant_id = $1 AND id = ANY($2)",
    )
    .bind(tenant_id)
    .bind(&wanted)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| "internal")?;
    if rows.len() != wanted.len() {
        return Err("not_found");
    }
    Ok(rows
        .into_iter()
        .map(|(id, filename, mime, bytes, sha256)| {
            (
                id,
                AssetMeta {
                    filename,
                    mime,
                    bytes,
                    sha256,
                },
            )
        })
        .collect())
}

fn approved_assets_prompt(meta: &BTreeMap<Uuid, AssetMeta>) -> Vec<Value> {
    meta.iter()
        .map(|(id, asset)| {
            let hash =
                normalize_hash(&asset.sha256).unwrap_or_else(|| asset.sha256.trim().to_owned());
            json!({
                "fileId": id,
                "filename": asset.filename,
                "mime": asset.mime,
                "bytes": asset.bytes,
                "hash": format!("sha256:{hash}"),
            })
        })
        .collect()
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
        {
            return Err("asset_unsupported");
        }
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
    if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).authoring {
        return Ok(StoryboardRunOutcome::Skipped);
    }
    match generate_claimed(pool, llm, tenant, user, storyboard_id, claim).await {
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
pub(crate) async fn recover_motion_storyboard(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
) -> GenResult<StoryboardRunOutcome> {
    let claim: Option<(i32, DateTime<Utc>)> = {
        let mut tx = pool
            .begin_tenant(tenant, Some(user))
            .await
            .map_err(|_| "internal")?;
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
    generate_motion_storyboard_claimed(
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

async fn load_work(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
) -> Result<Option<StoryboardWork>, &'static str> {
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| "internal")?;
    let work: Option<StoryboardWork> = sqlx::query_as(
        "SELECT owner_user_id, title, shots_json, audio_json, assumptions_json, \
                design_system_id, design_snapshot_json, model, state, attempts, claimed_at \
         FROM prism_motion_storyboards \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(storyboard_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    tx.commit().await.map_err(|_| "internal")?;
    Ok(work)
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
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
) -> GenResult<StoryboardRunOutcome> {
    let Some(work) = load_work(pool, tenant, user, storyboard_id).await? else {
        return Ok(StoryboardRunOutcome::Skipped);
    };
    if work.state != "building"
        || work.attempts != claim.attempts
        || work.claimed_at != Some(claim.claimed_at)
        || work.owner_user_id != user.as_uuid()
    {
        return Ok(StoryboardRunOutcome::Skipped);
    }
    let file_ids = storyboard_file_ids(&work.shots_json, &work.audio_json);
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| "internal")?;
    let asset_meta = match load_asset_meta(tx.conn(), tenant.as_uuid(), &file_ids).await {
        Ok(meta) => meta,
        Err(code) => {
            tx.commit().await.map_err(|_| "internal")?;
            let diagnostic = if code == "not_found" {
                "An approved asset is no longer available."
            } else {
                BUILD_FAILED_DIAGNOSTIC
            };
            mark_failed(pool, tenant, user, storyboard_id, claim, code, diagnostic).await;
            return Ok(StoryboardRunOutcome::Failed);
        }
    };
    tx.commit().await.map_err(|_| "internal")?;
    let context = json!({
        "storyboard": {
            "title": work.title,
            "shots": work.shots_json,
            "audio": work.audio_json,
            "assumptions": work.assumptions_json,
        },
        "design": work.design_snapshot_json,
        "approvedAssets": approved_assets_prompt(&asset_meta),
    });
    let context_text = serde_json::to_string(&context).map_err(|_| "internal")?;
    let user_prompt = format!(
        "Build the Motion scene for this confirmed storyboard.\n\n<storyboard_context>\n{context_text}\n</storyboard_context>"
    );
    let model = work.model.clone().unwrap_or_default();
    let reply_value = match super::model_call::call_json_model(
        pool,
        llm,
        tenant,
        user,
        UsagePurpose::PrismMotionStoryboard,
        BUILD_SYSTEM_PROMPT,
        &user_prompt,
        &model,
    )
    .await
    {
        Ok(value) => value,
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
    let body = serde_json::to_string(&reply_value).map_err(|_| "internal")?;
    let scene = match agents_prism::validate_scene(
        body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: motion_max_schema(),
        },
    ) {
        Ok(scene) => scene,
        Err(error) => {
            mark_failed(
                pool,
                tenant,
                user,
                storyboard_id,
                claim,
                "motion_invalid",
                &format!("{} at {}", error.code(), error.path()),
            )
            .await;
            return Ok(StoryboardRunOutcome::Failed);
        }
    };
    if let Err(code) = check_scene_assets(&scene, &asset_meta) {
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
    finish_ready(
        pool,
        tenant,
        user,
        storyboard_id,
        claim,
        &work,
        &model,
        &body,
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "final write needs the claimed storyboard identity, fence, work row and scene body"
)]
async fn finish_ready(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    storyboard_id: Uuid,
    claim: StoryboardClaim,
    work: &StoryboardWork,
    model: &str,
    body: &str,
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
    let title: String = work.title.trim().chars().take(200).collect();
    sqlx::query(
        "INSERT INTO prisms \
           (id, tenant_id, owner_user_id, kind, title, design_system_id, latest_version, \
            created_at, updated_at) \
         VALUES ($1, $2, $3, 'motion', $4, $5, 1, $6, $6)",
    )
    .bind(prism_id)
    .bind(tenant_uuid)
    .bind(work.owner_user_id)
    .bind(title)
    .bind(work.design_system_id)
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
    .bind(work.design_snapshot_json.as_ref())
    .bind(&entry_file)
    .bind(created)
    .bind(model)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    RbacStore::upsert_resource_grant(
        &mut tx,
        "prism",
        prism_id,
        PrincipalKind::User,
        work.owner_user_id,
        AccessLevel::Admin,
    )
    .await
    .map_err(|_| "internal")?;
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
