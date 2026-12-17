//! Background generation, model call, parsing and validation for Motion edit proposals.
//!
//! Shared by the API fast path and the worker recovery sweep. Generation owns a proposal through
//! `(attempts, claimed_at)` and every terminal write is fenced on that claim, so a stale runner
//! can never overwrite a newer claim's result (§6, §8).

use std::sync::Arc;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_llm::deadlines::StreamDeadlines;
use agents_prompts::{PromptId, prompt};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::model_call::{CallTurn, JsonCallReply, ProposalLlmConfig, call_json_conversation};
use super::proposal_dispatch::{RebuildError, rebuild_dispatch_context};
use super::proposal_reply::{
    ModelOutcome, ReplyValidation, ReplyValidationContext, validate_reply,
};
use super::proposal_validate::{CandidateError, PreparedCandidate, ProposalFlags};
use crate::usage::UsagePurpose;

const GENERATION_SYSTEM_PROMPT: &str = prompt(PromptId::PrismMotionProposal).text;
const MAX_REPAIR_PASSES: u8 = 1;

/// A running generator's claim is abandoned after this many seconds and may be recovered.
pub const PROPOSAL_CLAIM_LEASE_SECS: i64 = 180;
/// A proposal is claimed at most this many times (initial attempt plus one recovery).
pub const PROPOSAL_ATTEMPT_CAP: i32 = 2;
/// Client polling interval while a proposal is still being generated.
pub const RETRY_AFTER_MS: i64 = 1_000;

/// Safe retriable failure used when every generation attempt was interrupted or exhausted.
pub(crate) const RECOVERY_ERROR_CODE: &str = "unavailable";
pub(crate) const RECOVERY_DIAGNOSTIC: &str =
    "Proposal generation was interrupted. Request a new proposal.";

/// LLM environment resolved once by the server composition root and the worker sweep.
#[derive(Debug, Clone)]
pub struct LlmEnv {
    pub base_url: Option<Arc<str>>,
    pub api_key: Option<Arc<str>>,
    pub default_model: Arc<str>,
}

impl LlmEnv {
    /// Reads the same LLM environment variables as the API server (`TENCENT_KEY` auto-wires
    /// TokenHub International when no explicit base URL is set).
    #[must_use]
    pub fn from_env() -> Self {
        let api_key = std::env::var("RANTAI_LLM_API_KEY")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("TENCENT_KEY").ok().filter(|s| !s.is_empty()))
            .map(Arc::<str>::from);
        let base_url = std::env::var("RANTAI_LLM_BASE_URL")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("TENCENT_KEY")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(|_| "https://tokenhub-intl.tencentcloudmaas.com/v1".to_owned())
            })
            .map(Arc::<str>::from);
        let default_model = std::env::var("RANTAI_LLM_DEFAULT_MODEL")
            .ok()
            .filter(|s| !s.is_empty())
            .map(Arc::<str>::from)
            .unwrap_or_else(|| {
                if base_url.is_some() {
                    Arc::from("hy4-flash")
                } else {
                    Arc::from("local-echo")
                }
            });
        Self {
            base_url,
            api_key,
            default_model,
        }
    }

    #[must_use]
    pub fn config(&self) -> ProposalLlmConfig {
        ProposalLlmConfig {
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            deadlines: StreamDeadlines::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ClaimMode {
    Initial,
    Stale,
}

#[derive(Debug, Clone, Copy)]
pub struct ProposalClaim {
    pub attempts: i32,
    pub claimed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalRunOutcome {
    Skipped,
    Validating,
    Ready,
    NeedsInput,
    Stale,
    Failed,
    Superseded,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct WorkRow {
    base_version: i32,
    scope: String,
    allow_duration_change: bool,
    allow_asset_replacement: bool,
    allow_reparenting: bool,
    instruction: Option<String>,
    model: Option<String>,
}

type GenResult<T> = Result<T, &'static str>;

/// Claims a queued proposal immediately (API fast path) or a lease-expired proposal (worker sweep).
/// Only one runner can own a claim: the conditional UPDATE is atomic and increments `attempts`.
async fn claim_proposal(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    mode: ClaimMode,
) -> GenResult<Option<(ProposalClaim, WorkRow)>> {
    let tenant_uuid = tenant.as_uuid();
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| "internal")?;
    if !super::switches::MotionSwitches::from_env(tenant_uuid).proposals {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(None);
    }
    let claimed: Option<(i32, DateTime<Utc>)> = sqlx::query_as(
        "UPDATE prism_motion_proposals \
         SET state = 'generating', attempts = attempts + 1, claimed_at = now(), updated_at = now(), \
             operations_json = '[]'::jsonb, outcomes_json = '[]'::jsonb, \
             candidate_digest = NULL, candidate_body = NULL, duration_delta_frames = 0, \
             affected_scope_json = '{}'::jsonb, error_code = NULL, \
             diagnostics_json = '[]'::jsonb \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND expires_at > now() AND attempts < $4 \
           AND ( \
             ($5::bool AND state = 'queued') \
             OR (NOT $5::bool AND ( \
               (state = 'queued' AND updated_at < now() - make_interval(secs => $6)) \
               OR (state = 'generating' \
                   AND (claimed_at IS NULL \
                        OR claimed_at < now() - make_interval(secs => $6))) \
             )) \
           ) \
         RETURNING attempts, claimed_at",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .bind(PROPOSAL_ATTEMPT_CAP)
    .bind(matches!(mode, ClaimMode::Initial))
    .bind(PROPOSAL_CLAIM_LEASE_SECS)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    let Some((attempts, claimed_at)) = claimed else {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposals \
             SET state = 'expired', operations_json = '[]'::jsonb, candidate_digest = NULL, \
                 candidate_body = NULL, duration_delta_frames = 0, \
                 diagnostics_json = '[\"Proposal expired.\"]'::jsonb, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
               AND expires_at <= now() \
               AND state IN ('queued', 'generating', 'validating')",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(proposal_id)
        .execute(tx.conn())
        .await;
        tx.commit().await.map_err(|_| "internal")?;
        return Ok(None);
    };
    let work: Option<WorkRow> = sqlx::query_as(
        "SELECT base_version, scope, allow_duration_change, allow_asset_replacement, \
                allow_reparenting, instruction, model \
         FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
    )
    .bind(tenant_uuid)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| "internal")?;
    tx.commit().await.map_err(|_| "internal")?;
    Ok(work.map(|work| {
        (
            ProposalClaim {
                attempts,
                claimed_at,
            },
            work,
        )
    }))
}

/// Runs generation for a newly created proposal (API fast path).
///
/// # Errors
/// Returns `"internal"` when the claim or a database step fails unexpectedly.
pub async fn generate_motion_proposal(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> GenResult<ProposalRunOutcome> {
    run_generation(
        pool,
        llm,
        tenant,
        user,
        prism_id,
        proposal_id,
        ClaimMode::Initial,
    )
    .await
}

/// Reclaims and re-runs a proposal whose claim lease expired (worker sweep).
pub(crate) async fn recover_motion_proposal(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> GenResult<ProposalRunOutcome> {
    run_generation(
        pool,
        llm,
        tenant,
        user,
        prism_id,
        proposal_id,
        ClaimMode::Stale,
    )
    .await
}

async fn run_generation(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    mode: ClaimMode,
) -> GenResult<ProposalRunOutcome> {
    if !super::switches::MotionSwitches::from_env(tenant.as_uuid()).proposals {
        return Ok(ProposalRunOutcome::Skipped);
    }
    let Some((claim, work)) =
        claim_proposal(pool, tenant, user, prism_id, proposal_id, mode).await?
    else {
        return Ok(ProposalRunOutcome::Skipped);
    };
    match generate_claimed(pool, llm, tenant, user, prism_id, proposal_id, claim, &work).await {
        Ok(outcome) => Ok(outcome),
        Err(code) => {
            tracing::warn!(
                tenant_id = %tenant,
                prism_id = %prism_id,
                proposal_id = %proposal_id,
                error = code,
                "motion proposal generation failed"
            );
            mark_failed(
                pool,
                tenant,
                user,
                prism_id,
                proposal_id,
                claim,
                "internal",
                vec!["The proposal could not be generated.".to_owned()],
            )
            .await;
            Ok(ProposalRunOutcome::Failed)
        }
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "fenced write needs the proposal identity, claim fence and outcome payload"
)]
async fn mark_failed(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: ProposalClaim,
    error_code: &str,
    diagnostics: Vec<String>,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return;
    };
    let updated = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'failed', error_code = $4, diagnostics_json = $5, \
             operations_json = '[]'::jsonb, outcomes_json = '[]'::jsonb, \
             candidate_digest = NULL, candidate_body = NULL, duration_delta_frames = 0, \
             updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('generating', 'validating') \
           AND attempts = $6 AND claimed_at = $7",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(error_code)
    .bind(json!(&diagnostics))
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .execute(tx.conn())
    .await;
    let Ok(updated) = updated else {
        return;
    };
    if updated.rows_affected() == 0 {
        let _ = tx.rollback().await;
        return;
    }
    let _ = sqlx::query(
        "UPDATE prism_motion_proposal_roots SET outcome = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

#[allow(
    clippy::too_many_arguments,
    reason = "fenced write needs the proposal identity, claim fence and safe diagnostic"
)]
async fn mark_stale(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: ProposalClaim,
    diagnostic: &str,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return;
    };
    let updated = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'stale', error_code = 'conflict', diagnostics_json = $6, \
             operations_json = '[]'::jsonb, outcomes_json = '[]'::jsonb, \
             candidate_digest = NULL, candidate_body = NULL, duration_delta_frames = 0, \
             updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('generating', 'validating') \
           AND attempts = $4 AND claimed_at = $5",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .bind(json!([diagnostic]))
    .execute(tx.conn())
    .await;
    let Ok(updated) = updated else {
        return;
    };
    if updated.rows_affected() == 0 {
        let _ = tx.rollback().await;
        return;
    }
    let _ = sqlx::query(
        "UPDATE prism_motion_proposal_roots SET outcome = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

#[allow(
    clippy::too_many_arguments,
    reason = "fenced write needs the proposal identity, claim fence and outcome payload"
)]
async fn finish_validating(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: ProposalClaim,
    candidate: &PreparedCandidate,
    outcomes: &[ModelOutcome],
) -> GenResult<bool> {
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| "internal")?;
    let outcomes_json: Vec<Value> = outcomes
        .iter()
        .map(|outcome| {
            json!({
                "rootId": outcome.root_id,
                "result": outcome.result,
                "summary": outcome.summary,
            })
        })
        .collect();
    let updated = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'validating', operations_json = $6, outcomes_json = $7, \
             candidate_digest = $8, candidate_body = $9, duration_delta_frames = $10, \
             affected_scope_json = $11, diagnostics_json = '[]'::jsonb, error_code = NULL, \
             updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('generating', 'validating') \
           AND attempts = $4 AND claimed_at = $5 AND expires_at > now()",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .bind(json!(&candidate.operations))
    .bind(json!(&outcomes_json))
    .bind(&candidate.candidate_digest)
    .bind(&candidate.candidate_body)
    .bind(candidate.duration_delta_frames)
    .bind(&candidate.affected_scope)
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    if updated.rows_affected() == 0 {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(false);
    }
    for outcome in outcomes {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposal_roots SET outcome = $4, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 AND root_id = $5",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(&outcome.result)
        .bind(outcome.root_id)
        .execute(tx.conn())
        .await;
    }
    tx.commit().await.map_err(|_| "internal")?;
    Ok(true)
}

async fn finish_needs_input(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: ProposalClaim,
    outcomes: &[ModelOutcome],
) -> GenResult<bool> {
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| "internal")?;
    let outcomes_json: Vec<Value> = outcomes
        .iter()
        .map(|outcome| {
            json!({
                "rootId": outcome.root_id,
                "result": outcome.result,
                "summary": outcome.summary,
            })
        })
        .collect();
    let updated = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'needs_input', operations_json = '[]'::jsonb, outcomes_json = $6, \
             candidate_digest = NULL, candidate_body = NULL, duration_delta_frames = 0, \
             error_code = 'conflict', \
             diagnostics_json = '[\"Conflicting feedback needs an editor decision.\"]'::jsonb, \
             updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('generating', 'validating') \
           AND attempts = $4 AND claimed_at = $5 AND expires_at > now()",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .bind(json!(&outcomes_json))
    .execute(tx.conn())
    .await
    .map_err(|_| "internal")?;
    if updated.rows_affected() == 0 {
        tx.rollback().await.map_err(|_| "internal")?;
        return Ok(false);
    }
    for outcome in outcomes {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposal_roots SET outcome = $4, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 AND root_id = $5",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(&outcome.result)
        .bind(outcome.root_id)
        .execute(tx.conn())
        .await;
    }
    tx.commit().await.map_err(|_| "internal")?;
    Ok(true)
}

#[allow(
    clippy::too_many_arguments,
    reason = "fenced write needs the proposal identity, claim fence and outcome payload"
)]
async fn fail_generation(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: ProposalClaim,
    code: &str,
    diagnostic: &str,
) -> ProposalRunOutcome {
    mark_failed(
        pool,
        tenant,
        user,
        prism_id,
        proposal_id,
        claim,
        code,
        vec![diagnostic.to_owned()],
    )
    .await;
    ProposalRunOutcome::Failed
}

#[allow(
    clippy::too_many_arguments,
    reason = "pausing restores the claim fence without fabricating a failure or consuming an attempt"
)]
async fn park_paused_proposal(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: ProposalClaim,
    before_first_call: bool,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return;
    };
    if before_first_call {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposals \
             SET state = 'queued', attempts = attempts - 1, claimed_at = NULL, \
                 updated_at = now() - make_interval(secs => $6) \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
               AND state = 'generating' AND attempts = $4 AND claimed_at = $5",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(claim.attempts)
        .bind(claim.claimed_at)
        .bind(PROPOSAL_CLAIM_LEASE_SECS)
        .execute(tx.conn())
        .await;
    } else {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposals \
             SET claimed_at = now() - make_interval(secs => $6) \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
               AND state = 'generating' AND attempts = $4 AND claimed_at = $5",
        )
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(claim.attempts)
        .bind(claim.claimed_at)
        .bind(PROPOSAL_CLAIM_LEASE_SECS)
        .execute(tx.conn())
        .await;
    }
    let _ = tx.commit().await;
}

#[allow(
    clippy::too_many_arguments,
    reason = "generation needs the claimed work identity, claim fence and resolved model plumbing"
)]
async fn generate_claimed(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    prism_id: Uuid,
    proposal_id: Uuid,
    claim: ProposalClaim,
    work: &WorkRow,
) -> GenResult<ProposalRunOutcome> {
    let flags = ProposalFlags {
        allow_duration_change: work.allow_duration_change,
        allow_asset_replacement: work.allow_asset_replacement,
        allow_reparenting: work.allow_reparenting,
    };
    let mut history: Vec<CallTurn> = Vec::new();
    let mut repair_passes: u8 = 0;
    loop {
        // Rebuild the pinned context from one snapshot before every dispatch, including repairs.
        let dispatch = match rebuild_dispatch_context(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            work.base_version,
            &work.scope,
            flags,
            work.instruction.as_deref(),
            claim.attempts,
            claim.claimed_at,
        )
        .await
        {
            Ok(dispatch) => dispatch,
            Err(RebuildError::Stale(diagnostic)) => {
                mark_stale(pool, tenant, user, prism_id, proposal_id, claim, diagnostic).await;
                return Ok(ProposalRunOutcome::Stale);
            }
            Err(RebuildError::Failed(code, diagnostic)) => {
                return Ok(fail_generation(
                    pool,
                    tenant,
                    user,
                    prism_id,
                    proposal_id,
                    claim,
                    code,
                    diagnostic,
                )
                .await);
            }
            Err(RebuildError::Paused) => {
                let before_first_call = repair_passes == 0 && history.is_empty();
                park_paused_proposal(
                    pool,
                    tenant,
                    user,
                    prism_id,
                    proposal_id,
                    claim,
                    before_first_call,
                )
                .await;
                return Ok(ProposalRunOutcome::Skipped);
            }
            Err(RebuildError::Internal) => return Err("internal"),
        };
        let user_prompt = format!(
            "Plan scoped Motion edits from the selected review threads.\n\n<proposal_context>\n{}\n</proposal_context>",
            dispatch.context_text
        );
        let mut turns = vec![
            CallTurn::system(GENERATION_SYSTEM_PROMPT),
            CallTurn::user(user_prompt),
        ];
        turns.extend(history.iter().cloned());
        let model = if dispatch.model.trim().is_empty() {
            work.model.clone().unwrap_or_default()
        } else {
            dispatch.model.clone()
        };
        let reply = match call_json_conversation(
            pool,
            llm,
            tenant,
            user,
            UsagePurpose::PrismMotionProposal,
            &turns,
            &model,
        )
        .await
        {
            Ok(reply) => reply,
            Err(error) => {
                return Ok(fail_generation(
                    pool,
                    tenant,
                    user,
                    prism_id,
                    proposal_id,
                    claim,
                    error.code,
                    error.diagnostic,
                )
                .await);
            }
        };
        let context = ReplyValidationContext {
            selected: &dispatch.selected,
            base_scene: &dispatch.base_scene,
            plan: &dispatch.plan,
            flags: dispatch.flags,
            pool,
            tenant,
            user,
            prism_id,
            base_version: work.base_version,
            source_sha256: &dispatch.source_sha256,
        };
        let (reply_text, validation) = match reply {
            JsonCallReply::Parsed { value, text } => {
                let validation = validate_reply(value, &context).await;
                (text, validation)
            }
            JsonCallReply::Invalid { error, text } => (
                text,
                Err(CandidateError {
                    error_code: error.code,
                    diagnostics: vec![error.diagnostic.to_owned()],
                }),
            ),
        };
        match validation {
            Ok(ReplyValidation::Ready {
                candidate,
                outcomes,
            }) => {
                if let Err(error) = rebuild_dispatch_context(
                    pool,
                    tenant,
                    user,
                    prism_id,
                    proposal_id,
                    work.base_version,
                    &work.scope,
                    flags,
                    work.instruction.as_deref(),
                    claim.attempts,
                    claim.claimed_at,
                )
                .await
                {
                    match error {
                        RebuildError::Stale(diagnostic) => {
                            mark_stale(
                                pool,
                                tenant,
                                user,
                                prism_id,
                                proposal_id,
                                claim,
                                diagnostic,
                            )
                            .await;
                            return Ok(ProposalRunOutcome::Stale);
                        }
                        RebuildError::Failed(code, diagnostic) => {
                            return Ok(fail_generation(
                                pool,
                                tenant,
                                user,
                                prism_id,
                                proposal_id,
                                claim,
                                code,
                                diagnostic,
                            )
                            .await);
                        }
                        // A completed paid reply is a safe checkpoint even while paused.
                        RebuildError::Paused => {}
                        RebuildError::Internal => return Err("internal"),
                    }
                }
                let finished = finish_validating(
                    pool,
                    tenant,
                    user,
                    prism_id,
                    proposal_id,
                    claim,
                    &candidate,
                    &outcomes,
                )
                .await?;
                return Ok(if finished {
                    ProposalRunOutcome::Validating
                } else {
                    ProposalRunOutcome::Superseded
                });
            }
            Ok(ReplyValidation::NeedsInput { outcomes }) => {
                if let Err(error) = rebuild_dispatch_context(
                    pool,
                    tenant,
                    user,
                    prism_id,
                    proposal_id,
                    work.base_version,
                    &work.scope,
                    flags,
                    work.instruction.as_deref(),
                    claim.attempts,
                    claim.claimed_at,
                )
                .await
                {
                    match error {
                        RebuildError::Stale(diagnostic) => {
                            mark_stale(
                                pool,
                                tenant,
                                user,
                                prism_id,
                                proposal_id,
                                claim,
                                diagnostic,
                            )
                            .await;
                            return Ok(ProposalRunOutcome::Stale);
                        }
                        RebuildError::Failed(code, diagnostic) => {
                            return Ok(fail_generation(
                                pool,
                                tenant,
                                user,
                                prism_id,
                                proposal_id,
                                claim,
                                code,
                                diagnostic,
                            )
                            .await);
                        }
                        // A completed paid reply is a safe checkpoint even while paused.
                        RebuildError::Paused => {}
                        RebuildError::Internal => return Err("internal"),
                    }
                }
                let finished =
                    finish_needs_input(pool, tenant, user, prism_id, proposal_id, claim, &outcomes)
                        .await?;
                return Ok(if finished {
                    ProposalRunOutcome::NeedsInput
                } else {
                    ProposalRunOutcome::Superseded
                });
            }
            Err(error) if error.error_code != "internal" && repair_passes < MAX_REPAIR_PASSES => {
                repair_passes += 1;
                history.push(CallTurn::assistant(reply_text));
                history.push(CallTurn::user(repair_prompt(&error.diagnostics)));
            }
            Err(error) => {
                mark_failed(
                    pool,
                    tenant,
                    user,
                    prism_id,
                    proposal_id,
                    claim,
                    error.error_code,
                    error.diagnostics,
                )
                .await;
                return Ok(ProposalRunOutcome::Failed);
            }
        }
    }
}

fn repair_prompt(diagnostics: &[String]) -> String {
    let mut out = String::from("Your previous reply failed validation with these diagnostics:\n");
    for diagnostic in diagnostics.iter().take(8) {
        let clipped: String = diagnostic.chars().take(500).collect();
        out.push_str("- ");
        out.push_str(&clipped);
        out.push('\n');
    }
    out.push_str(
        "Return only one corrected JSON object with the exact reply shape. Fix every named field, type or value using the operationSchema and workedExample in the proposal context. Keep the valid parts unchanged and return exactly one outcome for every selected rootId.",
    );
    out
}
