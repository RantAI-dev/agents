//! The one automatic repair of an invalid answer artifact: the exact stored source and its
//! diagnostics go back to the model that wrote that version (`prism_versions.model`), the
//! reply passes the same output guard as a turn, and the corrected source is validated again
//! before it may become a new version. At most one repair per chat occurrence: the claim is an
//! atomic update, so racing requests or a retry cannot both repair the same occurrence.

use std::sync::Arc;
use std::time::Duration;

use agents_auth::sessions::Principal;
use agents_db::ai_policy::AiPolicyStore;
use agents_db::rbac::AccessLevel;
use agents_guard::{CompiledPolicy, Placeholders};
use agents_kernel::{ApiError, ErrorCode, PrismId};
use agents_llm::TokenUsage;
use agents_llm::client::{Cancel, LlmDelta};
use agents_mcp::jcs::sha256_hex;
use agents_prism::{ManifestFileEntry, PrismKind, build_manifest};
use agents_prompts::{PromptId, prompt};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::prism_repair_finish::finish_failed;
pub use super::prism_repair_finish::finish_failed_for_test;
use super::prism_save::{content_type_for, entry_file_for, parse_stored_language};
use super::prism_save_helpers::is_active_tenant_member;
use super::prism_validate::{
    OccurrenceKey, PendingPrismCheck, ValidationOutcome, VersionValidation, validate_and_store,
};
use super::prisms::parse_prism_kind;
use super::shared::{authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::routes_workspace::chat_guard::{OutputGuard, pseudonymize_source};
use crate::routes_workspace::chat_replies::build_llm_request;
use crate::routes_workspace::output_guard::final_safety_check;
use crate::routes_workspace::prism_turn::usable_version_model;
use crate::routes_workspace::safety_guard::{
    AnswerSafety, answer_safety, read_tenant_endpoint, resolve_guard,
};
use crate::routes_workspace::usage::{SideUsage, UsagePurpose, record_side_usage};
use agents_sandbox::artifact_tags::{parse_answer_artifacts, unwrap_fence};

/// After this long a repair claim left by a crash may be taken again.
const REPAIR_CLAIM_STALE_MINUTES: i64 = 15;

const REPAIR_SYSTEM_PROMPT: &str = prompt(PromptId::PrismRepair).text;

/// A repair that takes longer than this is given up, well before its claim may be taken again.
const REPAIR_TIMEOUT: Duration = Duration::from_secs(300);

/// How often, one second apart, to look again at a check another request is running.
const CHECK_WAITS: u32 = 120;

/// The user prompt for a repair: the exact stored source and the diagnostics that failed it.
pub(crate) fn repair_prompt(source: &str, diagnostics: &[String]) -> String {
    let listed = if diagnostics.is_empty() {
        "The build check failed, with no further detail recorded.".to_owned()
    } else {
        diagnostics
            .iter()
            .map(|d| format!("- {d}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        "This artifact source failed its build check.\n\nDiagnostics:\n{listed}\n\n\
         Stored source:\n{source}\n\nReturn the corrected source only."
    )
}

/// The corrected source from a repair reply: exactly one complete artifact tag of the expected kind
/// when the model wrapped one, otherwise the reply with any outer fence unwrapped (the stored source
/// was already unwrapped). Two tags, an incomplete tag or a different kind is a failure.
pub(crate) fn extract_candidate(reply: &str, expected: PrismKind) -> Option<String> {
    let artifacts = parse_answer_artifacts(reply);
    let candidate = if artifacts.is_empty() {
        unwrap_fence(reply)
    } else {
        if artifacts.len() != 1 {
            return None;
        }
        let artifact = artifacts.first()?;
        if artifact.incomplete || artifact.kind != expected || artifact.body.trim().is_empty() {
            return None;
        }
        artifact.body.clone()
    };
    (!candidate.trim().is_empty()).then_some(candidate)
}

/// Whether an occurrence row may be claimed for repair now: never claimed, or a claim a crash
/// left stale. A final outcome (`first_pass`, `repaired`, `failed`) is never claimed again.
pub(crate) fn repair_claimable(
    status: Option<&str>,
    claimed_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> bool {
    match status {
        None => true,
        Some("repairing") => claimed_at.is_some_and(|at| {
            now.signed_duration_since(at) >= TimeDelta::minutes(REPAIR_CLAIM_STALE_MINUTES)
        }),
        Some(_) => false,
    }
}

/// Runs the post-commit pass for every artifact a finished turn saved: validate each version,
/// then repair the invalid ones once. Failures here never fail the turn; they are recorded on
/// the version and its occurrence instead.
pub(crate) async fn run_checks(
    state: AppState,
    principal: Principal,
    checks: Vec<PendingPrismCheck>,
    policy: Arc<CompiledPolicy>,
) {
    super::prism_checks::wait_for_gate(&state).await;
    for check in checks {
        let occurrence = OccurrenceKey {
            chat_id: check.chat_id,
            message_id: check.message_id.clone(),
            ordinal: check.ordinal,
        };
        let Some(view) = checked_view(&state, &principal, &check, &occurrence).await else {
            continue;
        };
        if view.validation_status == "invalid" {
            attempt_repair(
                &state,
                &principal,
                &check,
                &view.validation_diagnostics,
                &policy,
            )
            .await;
        }
    }
}

/// The finished check of one version. The browser's own save of the same answer may have started it
/// first; that request repairs nothing, so this pass waits for its result.
async fn checked_view(
    state: &AppState,
    principal: &Principal,
    check: &PendingPrismCheck,
    occurrence: &OccurrenceKey,
) -> Option<VersionValidation> {
    for _ in 0..CHECK_WAITS {
        let view = validate_and_store(
            state,
            principal,
            check.prism_id,
            check.version,
            Some(occurrence),
        )
        .await
        .ok()?;
        if view.validation_status != "checking" {
            return Some(view);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    None
}

struct RepairContext {
    kind: String,
    title: String,
    body: String,
    model: Option<String>,
    entry_file: String,
    language: Option<String>,
    design_snapshot: Option<Value>,
    claimed_at: DateTime<Utc>,
}

/// Loads everything a repair needs and claims the occurrence in the same short transaction.
/// Returns `None` when the occurrence is ineligible (gone, incognito, withdrawn, already
/// repaired, or a newer version saved meanwhile) or when another caller holds the claim.
async fn claim_repair(
    state: &AppState,
    principal: &Principal,
    check: &PendingPrismCheck,
) -> Result<Option<RepairContext>, ApiError> {
    let tenant = principal.tenant_id.as_uuid();
    let mut tx = tenant_tx(state, principal).await?;
    if !is_active_tenant_member(&mut tx, principal.user_id).await? {
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    }
    let edit_req = resource_request(
        principal.user_id,
        "prisms",
        "prism",
        check.prism_id,
        "edit",
        AccessLevel::Edit,
    );
    if authorize(&mut tx, &edit_req, ErrorCode::NotFound)
        .await
        .is_err()
    {
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    }
    type ClaimRow = (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<Value>,
        i32,
        bool,
        String,
        Option<String>,
        Option<String>,
        Option<DateTime<Utc>>,
        Option<String>,
        Vec<i32>,
    );
    let row: Option<ClaimRow> = sqlx::query_as(
        "SELECT p.kind, p.title, COALESCE(v.body_content, ''), v.model, v.entry_file, \
                v.language, v.design_snapshot_json, p.latest_version, s.is_incognito, \
                COALESCE(m.status, ''), m.stopped, m.finish_outcome, o.repair_claimed_at, \
                o.repair_status, COALESCE(m.prism_draft_ordinals, '{}') \
         FROM prism_versions v \
         JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
         JOIN chat_prism_occurrences o ON o.tenant_id = v.tenant_id AND o.prism_id = v.prism_id \
           AND o.version = v.version AND o.chat_id = $4 AND o.message_id = $5 AND o.ordinal = $6 \
           AND o.outcome = 'saved' \
         JOIN chat_sessions s ON s.tenant_id = o.tenant_id AND s.id = o.chat_id \
           AND s.deleted_at IS NULL \
         LEFT JOIN chat_messages m ON m.tenant_id = o.tenant_id AND m.session_id = o.chat_id \
           AND m.id = $7::uuid \
         WHERE v.tenant_id = $1 AND v.prism_id = $2 AND v.version = $3",
    )
    .bind(tenant)
    .bind(check.prism_id)
    .bind(check.version)
    .bind(check.chat_id)
    .bind(&check.message_id)
    .bind(check.ordinal)
    .bind(&check.message_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some((
        kind,
        title,
        body,
        model,
        entry_file,
        language,
        design_snapshot,
        latest_version,
        is_incognito,
        message_status,
        stopped,
        finish_outcome,
        claimed_at,
        repair_status,
        draft_ordinals,
    )) = row
    else {
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    };
    let eligible = !is_incognito
        && latest_version == check.version
        && message_status == "active"
        && stopped.is_none()
        && !matches!(finish_outcome.as_deref(), Some("failed" | "truncated"))
        && !draft_ordinals.contains(&check.ordinal)
        && repair_claimable(repair_status.as_deref(), claimed_at, Utc::now());
    if !eligible {
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    }
    if kind == "motion" && !agents_worker::motion::MotionSwitches::from_env(tenant).authoring {
        // A disabled authoring switch pauses repair without claiming, failing or spending an
        // attempt; the next pass after re-enable resumes the same logical repair.
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    }
    let claimed = sqlx::query(
        "UPDATE chat_prism_occurrences SET repair_status = 'repairing', repair_claimed_at = now() \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4 \
           AND prism_id = $5 AND version = $6 \
           AND (repair_status IS NULL \
                OR (repair_status = 'repairing' \
                    AND repair_claimed_at < now() - interval '15 minutes'))",
    )
    .bind(tenant)
    .bind(check.chat_id)
    .bind(&check.message_id)
    .bind(check.ordinal)
    .bind(check.prism_id)
    .bind(check.version)
    .execute(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if claimed.rows_affected() == 0 {
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    }
    let claim_row: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT repair_claimed_at FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4",
    )
    .bind(tenant)
    .bind(check.chat_id)
    .bind(&check.message_id)
    .bind(check.ordinal)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    tx.commit()
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some(claimed_at) = claim_row else {
        return Ok(None);
    };
    let kind_enum = parse_prism_kind(&kind).ok_or_else(|| ApiError::new(ErrorCode::Internal))?;
    let entry_file = entry_file
        .unwrap_or_else(|| entry_file_for(kind_enum, parse_stored_language(language.as_deref())));
    Ok(Some(RepairContext {
        kind,
        title,
        body,
        model,
        entry_file,
        language,
        design_snapshot,
        claimed_at,
    }))
}

/// Test hook for exercising `store_repaired` concurrency races against grant revocation,
/// message withdrawal, and follow-up turns.
#[doc(hidden)]
#[allow(
    clippy::too_many_arguments,
    reason = "test hook mirroring store_repaired inputs"
)]
pub async fn store_repaired_for_test(
    state: &AppState,
    principal: &Principal,
    chat_id: Uuid,
    message_id: String,
    ordinal: i32,
    prism_id: Uuid,
    version: i32,
    kind: &str,
    entry_file: &str,
    candidate: &str,
    claimed_at: DateTime<Utc>,
) -> bool {
    store_repaired_with_barriers_for_test(
        state, principal, chat_id, message_id, ordinal, prism_id, version, kind, entry_file,
        candidate, claimed_at, None,
    )
    .await
}

/// Stage at which `store_repaired_with_barriers_for_test` pauses on its test barriers.
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RepairBarrierStage {
    /// Pause after locking `chat_sessions` (`FOR UPDATE`) and `chat_messages` (`FOR SHARE`),
    /// before locking `prisms` (`FOR UPDATE`).
    AfterSessionLock,
    /// Pause after locking both `chat_sessions`/`chat_messages` and `prisms` (`FOR UPDATE`).
    AfterPrismLock,
}

/// Test hook for deterministically coordinating `store_repaired` at a chosen lock boundary.
#[doc(hidden)]
#[allow(
    clippy::too_many_arguments,
    reason = "test hook mirroring store_repaired inputs"
)]
pub async fn store_repaired_with_barriers_for_test(
    state: &AppState,
    principal: &Principal,
    chat_id: Uuid,
    message_id: String,
    ordinal: i32,
    prism_id: Uuid,
    version: i32,
    kind: &str,
    entry_file: &str,
    candidate: &str,
    claimed_at: DateTime<Utc>,
    lock_barriers: Option<(
        RepairBarrierStage,
        std::sync::Arc<tokio::sync::Barrier>,
        std::sync::Arc<tokio::sync::Barrier>,
    )>,
) -> bool {
    store_repaired_with_pid_barriers_for_test(
        state,
        principal,
        chat_id,
        message_id,
        ordinal,
        prism_id,
        version,
        kind,
        entry_file,
        candidate,
        claimed_at,
        lock_barriers,
        None,
    )
    .await
}

/// Variant of `store_repaired_with_barriers_for_test` that writes `pg_backend_pid()` to `pid_out`.
#[doc(hidden)]
#[allow(
    clippy::too_many_arguments,
    reason = "test hook mirroring store_repaired plus PID"
)]
pub async fn store_repaired_with_pid_barriers_for_test(
    state: &AppState,
    principal: &Principal,
    chat_id: Uuid,
    message_id: String,
    ordinal: i32,
    prism_id: Uuid,
    version: i32,
    kind: &str,
    entry_file: &str,
    candidate: &str,
    claimed_at: DateTime<Utc>,
    lock_barriers: Option<(
        RepairBarrierStage,
        std::sync::Arc<tokio::sync::Barrier>,
        std::sync::Arc<tokio::sync::Barrier>,
    )>,
    pid_out: Option<std::sync::Arc<std::sync::atomic::AtomicI32>>,
) -> bool {
    let check = PendingPrismCheck {
        chat_id,
        message_id,
        ordinal,
        prism_id,
        version,
    };
    let ctx = RepairContext {
        kind: kind.to_owned(),
        title: "Test".to_owned(),
        body: String::new(),
        model: None,
        entry_file: entry_file.to_owned(),
        language: None,
        design_snapshot: None,
        claimed_at,
    };
    let checked = ValidationOutcome {
        status: "ok",
        diagnostics: Vec::new(),
    };
    store_repaired_inner(
        state,
        principal,
        &check,
        &ctx,
        candidate,
        &checked,
        claimed_at,
        lock_barriers,
        pid_out,
    )
    .await
}

async fn store_repaired(
    state: &AppState,
    principal: &Principal,
    check: &PendingPrismCheck,
    ctx: &RepairContext,
    candidate: &str,
    checked: &ValidationOutcome,
    claimed_at: DateTime<Utc>,
) -> bool {
    store_repaired_inner(
        state, principal, check, ctx, candidate, checked, claimed_at, None, None,
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal helper separating test lock barriers from production store_repaired"
)]
async fn store_repaired_inner(
    state: &AppState,
    principal: &Principal,
    check: &PendingPrismCheck,
    ctx: &RepairContext,
    candidate: &str,
    checked: &ValidationOutcome,
    claimed_at: DateTime<Utc>,
    lock_barriers: Option<(
        RepairBarrierStage,
        std::sync::Arc<tokio::sync::Barrier>,
        std::sync::Arc<tokio::sync::Barrier>,
    )>,
    pid_out: Option<std::sync::Arc<std::sync::atomic::AtomicI32>>,
) -> bool {
    let tenant = principal.tenant_id.as_uuid();
    let Some(kind) = parse_prism_kind(&ctx.kind) else {
        return false;
    };
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return false;
    };
    // Lock `chat_sessions` (`FOR UPDATE`) FIRST — matching `turn_store` and `save_chat_prism` —
    // then `chat_messages` (`FOR SHARE`), then `prisms` (`FOR UPDATE`), so concurrent follow-up
    // turns, manual saves, and repair publications strictly serialize on the session and cannot
    // deadlock on `chat_prism_bindings` <-> `prisms`.
    let session_live: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM chat_sessions \
         WHERE tenant_id = $1 AND id = $2 AND is_incognito = false AND deleted_at IS NULL \
         FOR UPDATE",
    )
    .bind(tenant)
    .bind(check.chat_id)
    .fetch_optional(tx.conn())
    .await
    .ok()
    .flatten();
    if session_live.is_none() {
        let _ = tx.rollback().await;
        return false;
    }
    let message_eligible: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM chat_messages \
         WHERE tenant_id = $1 AND session_id = $2 AND id = $3::uuid \
           AND status = 'active' AND stopped IS NULL \
           AND (finish_outcome IS NULL OR finish_outcome NOT IN ('failed', 'truncated')) \
           AND NOT ($4 = ANY(COALESCE(prism_draft_ordinals, '{}'))) \
         FOR SHARE",
    )
    .bind(tenant)
    .bind(check.chat_id)
    .bind(&check.message_id)
    .bind(check.ordinal)
    .fetch_optional(tx.conn())
    .await
    .ok()
    .flatten();
    if message_eligible.is_none() {
        let _ = tx.rollback().await;
        return false;
    }
    if let Some((RepairBarrierStage::AfterSessionLock, ref locked_barrier, ref release_barrier)) =
        lock_barriers
    {
        if let Some(ref slot) = pid_out
            && let Ok(pid) = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()")
                .fetch_one(tx.conn())
                .await
        {
            slot.store(pid, std::sync::atomic::Ordering::SeqCst);
        }
        locked_barrier.wait().await;
        release_barrier.wait().await;
    }
    // A newer version saved meanwhile wins; the repair goes nowhere.
    let head: Option<i32> = sqlx::query_scalar(
        "SELECT latest_version FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL FOR UPDATE",
    )
    .bind(tenant)
    .bind(check.prism_id)
    .fetch_optional(tx.conn())
    .await
    .ok()
    .flatten();
    let Some(head_version) = head.filter(|head| *head == check.version) else {
        let _ = tx.rollback().await;
        return false;
    };
    if let Some((RepairBarrierStage::AfterPrismLock, locked_barrier, release_barrier)) =
        lock_barriers
    {
        locked_barrier.wait().await;
        release_barrier.wait().await;
    }
    // Reauthorize the originating actor and confirm active tenant membership under both locks so
    // a concurrent grant revocation, membership suspension, or message withdrawal cannot race.
    if !is_active_tenant_member(&mut tx, principal.user_id)
        .await
        .unwrap_or(false)
    {
        let _ = tx.rollback().await;
        return false;
    }
    let edit_req = resource_request(
        principal.user_id,
        "prisms",
        "prism",
        check.prism_id,
        "edit",
        AccessLevel::Edit,
    );
    if authorize(&mut tx, &edit_req, ErrorCode::NotFound)
        .await
        .is_err()
    {
        let _ = tx.rollback().await;
        return false;
    }
    let admitted_grants = if kind == PrismKind::Motion {
        match super::motion_admission::admit_existing_motion_prism(
            tx.conn(),
            tenant,
            principal.user_id.as_uuid(),
            check.prism_id,
            Some(head_version),
            candidate,
            Some((check.prism_id, head_version)),
        )
        .await
        {
            Ok(admitted) => admitted.file_grants,
            Err(_) => {
                let _ = tx.rollback().await;
                return false;
            }
        }
    } else {
        Vec::new()
    };
    let Some(new_version) = head_version.checked_add(1) else {
        let _ = tx.rollback().await;
        return false;
    };
    let Ok(new_version_u32) = u32::try_from(new_version) else {
        let _ = tx.rollback().await;
        return false;
    };
    let manifest = match build_manifest(
        PrismId::from_uuid(check.prism_id),
        principal.tenant_id,
        new_version_u32,
        kind,
        ctx.entry_file.clone(),
        vec![ManifestFileEntry {
            path: ctx.entry_file.clone(),
            content_type: content_type_for(kind).to_owned(),
            size_bytes: u64::try_from(candidate.len()).unwrap_or_default(),
            sha256_hex: sha256_hex(candidate),
        }],
    ) {
        Ok(manifest) => manifest,
        Err(_) => {
            let _ = tx.rollback().await;
            return false;
        }
    };
    let diagnostics_json =
        serde_json::to_string(&checked.diagnostics).unwrap_or_else(|_| "[]".to_owned());
    let created = Utc::now();
    let lineage_json = super::motion_admission::motion_lineage_json(
        kind,
        head_version,
        new_version,
        &ctx.body,
        candidate,
        &[],
    );
    let inserted = sqlx::query(
        "INSERT INTO prism_versions \
           (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
            design_snapshot_json, entry_file, language, created_at, model, validation_status, \
            validation_diagnostics, validation_checked_at, repair_status, origin, lineage_json) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, now(), 'repaired', 'ai', $15)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(check.prism_id)
    .bind(new_version)
    .bind(manifest.s3_object_key())
    .bind(&manifest.content_sha256)
    .bind(candidate)
    .bind(ctx.design_snapshot.clone())
    .bind(&ctx.entry_file)
    .bind(ctx.language.as_deref())
    .bind(created)
    .bind(ctx.model.as_deref())
    .bind(checked.status)
    .bind(&diagnostics_json)
    .bind(&lineage_json)
    .execute(tx.conn())
    .await;
    if inserted.is_err() {
        let _ = tx.rollback().await;
        return false;
    }
    if crate::routes_assets::pins::carry_version_pins(
        &mut tx,
        principal,
        check.prism_id,
        new_version,
        head_version,
    )
    .await
    .is_err()
    {
        let _ = tx.rollback().await;
        return false;
    }
    if super::motion_version_identity::persist_version_identity(
        tx.conn(),
        kind == PrismKind::Motion,
        tenant,
        check.prism_id,
        new_version,
        &manifest.content_sha256,
        ctx.design_snapshot.as_ref(),
    )
    .await
    .is_err()
    {
        let _ = tx.rollback().await;
        return false;
    }
    if kind == PrismKind::Motion
        && agents_worker::motion::store_version_file_grants(
            tx.conn(),
            tenant,
            check.prism_id,
            new_version,
            &admitted_grants,
        )
        .await
        .is_err()
    {
        let _ = tx.rollback().await;
        return false;
    }
    let sha = sha256_hex(candidate);
    let moved = sqlx::query(
        "UPDATE chat_prism_occurrences SET version = $5, content_sha256 = $6, \
            repair_status = 'repaired', repaired_from_version = $8 \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4 \
           AND repair_status = 'repairing' AND repair_claimed_at = $7",
    )
    .bind(tenant)
    .bind(check.chat_id)
    .bind(&check.message_id)
    .bind(check.ordinal)
    .bind(new_version)
    .bind(&sha)
    .bind(claimed_at)
    .bind(check.version)
    .execute(tx.conn())
    .await;
    let moved = moved.is_ok_and(|result| result.rows_affected() == 1);
    if !moved {
        let _ = tx.rollback().await;
        return false;
    }
    let _ = sqlx::query(
        "UPDATE prisms SET latest_version = $1, updated_at = now() \
         WHERE tenant_id = $2 AND id = $3",
    )
    .bind(new_version)
    .bind(tenant)
    .bind(check.prism_id)
    .execute(tx.conn())
    .await;
    let _ = sqlx::query(
        "UPDATE prism_versions SET repair_status = 'repaired' \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(check.prism_id)
    .bind(check.version)
    .execute(tx.conn())
    .await;
    let _ = sqlx::query(
        "UPDATE chat_prism_bindings SET latest_version = $4, latest_sha256 = $5, updated_at = now() \
         WHERE tenant_id = $1 AND chat_id = $2 AND slug = $3 AND prism_id = $6",
    )
    .bind(tenant)
    .bind(check.chat_id)
    .bind(
        sqlx::query_scalar::<_, String>(
            "SELECT slug FROM chat_prism_occurrences \
             WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4",
        )
        .bind(tenant)
        .bind(check.chat_id)
        .bind(&check.message_id)
        .bind(check.ordinal)
        .fetch_optional(tx.conn())
        .await
        .ok()
        .flatten()
        .unwrap_or_default(),
    )
    .bind(new_version)
    .bind(&sha)
    .bind(check.prism_id)
    .execute(tx.conn())
    .await;
    tx.commit().await.is_ok()
}

/// The call is paid for whether or not its source can be used.
async fn record_usage(
    state: &AppState,
    principal: &Principal,
    provider_family: &str,
    model: &str,
    usage: TokenUsage,
) {
    let side = SideUsage {
        agent_id: None,
        is_incognito: false,
        provider_family,
        catalog_model: model,
        purpose: UsagePurpose::PrismRepair,
        cost_micro_usd: 0,
    };
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return;
    };
    if record_side_usage(&mut tx, side, usage).await.is_err() || tx.commit().await.is_err() {
        tracing::warn!("prism repair usage not recorded");
    }
}

async fn answer_safety_for_tenant(
    state: &AppState,
    principal: &Principal,
) -> Result<Option<AnswerSafety>, ()> {
    let mut tx = tenant_tx(state, principal).await.map_err(|_| ())?;
    let ai_policy = AiPolicyStore::get(&mut tx).await.map_err(|_| ())?;
    let endpoint = read_tenant_endpoint(&mut tx).await?;
    tx.commit().await.map_err(|_| ())?;
    let resolved = resolve_guard(state, principal.tenant_id, endpoint.as_ref());
    Ok(answer_safety(&resolved, &ai_policy.policy))
}

pub(crate) async fn attempt_repair(
    state: &AppState,
    principal: &Principal,
    check: &PendingPrismCheck,
    diagnostics: &[String],
    policy: &CompiledPolicy,
) {
    let Ok(Some(ctx)) = claim_repair(state, principal, check).await else {
        return;
    };
    let claimed_at = ctx.claimed_at;
    let Some(model) = usable_version_model(ctx.model.as_deref()) else {
        finish_failed(state, principal, check, claimed_at).await;
        return;
    };
    let safety = match answer_safety_for_tenant(state, principal).await {
        Ok(safety) => safety,
        Err(()) => {
            finish_failed(state, principal, check, claimed_at).await;
            return;
        }
    };
    let mut placeholders = Placeholders::default();
    let masked_body = pseudonymize_source(policy, &mut placeholders, &ctx.body);
    let mut masked_diagnostics = Vec::with_capacity(diagnostics.len());
    for diagnostic in diagnostics {
        masked_diagnostics.push(pseudonymize_source(policy, &mut placeholders, diagnostic));
    }
    let prompt = repair_prompt(&masked_body, &masked_diagnostics);
    let Some((client, request, provider_family)) = build_llm_request(
        state,
        &prompt,
        &model,
        REPAIR_SYSTEM_PROMPT,
        &[],
        &[],
        &[],
        Some(policy),
    ) else {
        finish_failed(state, principal, check, claimed_at).await;
        return;
    };
    let mut stream = client.stream(request, Cancel::never());
    let mut text = String::new();
    let mut usage: Option<TokenUsage> = None;
    // A reply that broke off or reached its length limit is half a document, so it repairs nothing.
    let whole = tokio::time::timeout(REPAIR_TIMEOUT, async {
        while let Some(delta) = stream.next_delta().await {
            match delta {
                Ok(LlmDelta::Text(part)) => text.push_str(&part),
                Ok(LlmDelta::Usage(reported)) => usage = Some(reported),
                Ok(LlmDelta::Done) => return true,
                Ok(LlmDelta::ToolCallDelta(_)) => {}
                Err(_) => return false,
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    drop(stream);
    if let Some(usage) = usage {
        record_usage(state, principal, provider_family, &model, usage).await;
    }
    if !whole {
        finish_failed(state, principal, check, claimed_at).await;
        return;
    }
    // The same output guard as a turn: a withdrawn reply repairs nothing.
    let (masked, answer, _) = OutputGuard::whole(policy, &text);
    if answer.retraction_reason().is_some() {
        finish_failed(state, principal, check, claimed_at).await;
        return;
    }
    if let Some(safety) = &safety {
        let (verdict, _, _) =
            final_safety_check(state, principal, false, safety, &prompt, &masked).await;
        if verdict.reason_code().is_some() {
            finish_failed(state, principal, check, claimed_at).await;
            return;
        }
    }
    let Some(expected_kind) = parse_prism_kind(&ctx.kind) else {
        finish_failed(state, principal, check, claimed_at).await;
        return;
    };
    let Some(candidate) = extract_candidate(&masked, expected_kind) else {
        finish_failed(state, principal, check, claimed_at).await;
        return;
    };
    let candidate = placeholders.restore(&candidate);
    let asset_pins = crate::routes_assets::render::load_pins_for_principal(
        state,
        principal,
        check.prism_id,
        check.version,
    )
    .await
    .unwrap_or_default();
    let checked = super::prism_validate::validate_body_with_assets(
        state,
        &ctx.kind,
        &ctx.title,
        &candidate,
        ctx.design_snapshot.as_ref(),
        Some(&asset_pins),
    )
    .await;
    if checked.status != "ok" {
        finish_failed(state, principal, check, claimed_at).await;
        return;
    }
    if store_repaired(
        state, principal, check, &ctx, &candidate, &checked, claimed_at,
    )
    .await
    {
        if ctx.kind == "motion"
            && let Some(new_version) = check.version.checked_add(1)
        {
            super::prism_motion_post::after_motion_version_saved(
                state,
                principal.tenant_id.as_uuid(),
                check.prism_id,
                new_version,
            )
            .await;
        }
    } else {
        finish_failed(state, principal, check, claimed_at).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repair_prompt_carries_the_exact_source_and_diagnostics() {
        let prompt = repair_prompt("<svg><rect></svg>", &["unclosed element <rect>".to_owned()]);
        assert!(prompt.contains("<svg><rect></svg>"), "{prompt}");
        assert!(prompt.contains("unclosed element <rect>"), "{prompt}");
        assert!(prompt.contains("corrected source only"), "{prompt}");
    }

    #[test]
    fn a_candidate_comes_from_one_expected_tag_or_a_bare_reply() {
        let tagged = extract_candidate(
            "Here you go <rantai-artifact id=\"x\" kind=\"svg\"><svg></svg></rantai-artifact>",
            PrismKind::Svg,
        );
        assert_eq!(tagged.as_deref(), Some("<svg></svg>"));
        let bare = extract_candidate("```svg\n<svg></svg>\n```", PrismKind::Svg);
        assert_eq!(bare.as_deref(), Some("<svg></svg>"));
        assert_eq!(extract_candidate("   ", PrismKind::Svg), None);

        let two = format!(
            "{}{}",
            "<rantai-artifact id=\"a\" kind=\"svg\"><svg/></rantai-artifact>",
            "<rantai-artifact id=\"b\" kind=\"svg\"><svg/></rantai-artifact>",
        );
        assert_eq!(extract_candidate(&two, PrismKind::Svg), None);
        let wrong = "<rantai-artifact id=\"a\" kind=\"html\"><p>x</p></rantai-artifact>";
        assert_eq!(extract_candidate(wrong, PrismKind::Svg), None);
        let incomplete = "<rantai-artifact id=\"a\" kind=\"svg\"><svg/>";
        assert_eq!(extract_candidate(incomplete, PrismKind::Svg), None);
    }

    #[test]
    fn only_an_unclaimed_or_stale_occurrence_can_be_claimed() {
        let at = Utc::now();
        assert!(repair_claimable(None, None, at));
        assert!(!repair_claimable(Some("repairing"), Some(at), at));
        let stale = at - TimeDelta::minutes(16);
        assert!(repair_claimable(Some("repairing"), Some(stale), at));
        assert!(!repair_claimable(Some("repaired"), Some(stale), at));
        assert!(!repair_claimable(Some("failed"), Some(stale), at));
        assert!(!repair_claimable(Some("first_pass"), None, at));
    }
}
