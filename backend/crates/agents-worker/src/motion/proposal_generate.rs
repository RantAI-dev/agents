//! Background generation, model call, parsing and validation for Motion edit proposals.
//!
//! Shared by the API fast path and the worker recovery sweep. Generation owns a proposal through
//! `(attempts, claimed_at)` and every terminal write is fenced on that claim, so a stale runner
//! can never overwrite a newer claim's result (§6, §8).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use agents_db::DbPool;
use agents_db::ai_policy::AiPolicyStore;
use agents_guard::{CompiledPolicy, Placeholders, pseudonymize_with};
use agents_kernel::{TenantId, UserId};
use agents_llm::TokenUsage;
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmRequest};
use agents_llm::deadlines::StreamDeadlines;
use agents_llm::provider::{detect_provider_family, is_loopback_base_url};
use agents_prompts::{PromptId, prompt};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::motion_max_schema;
use super::proposal_assets::check_approved_assets;
use super::proposal_scope::{StoredSelectedThread, build_scope_plan};
use super::proposal_validate::{
    CandidateError, PreparedCandidate, ProposalFlags, check_operation_shapes, prepare_candidate,
};
use crate::usage::{SideUsage, UsagePurpose, record_side_usage};

const GENERATION_SYSTEM_PROMPT: &str = prompt(PromptId::PrismMotionProposal).text;
const GENERATION_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_MODEL_REPLY_BYTES: usize = 1_048_576;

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

/// Model endpoint settings passed by the API server or assembled from the worker environment.
#[derive(Debug, Clone, Default)]
pub struct ProposalLlmConfig {
    pub base_url: Option<Arc<str>>,
    pub api_key: Option<Arc<str>>,
    pub deadlines: StreamDeadlines,
}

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
    Ready,
    NeedsInput,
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
    context_json: Value,
    selected_threads_json: Value,
    model: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelReply {
    #[serde(default)]
    operations: Vec<Value>,
    outcomes: Vec<ModelOutcome>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ModelOutcome {
    root_id: Uuid,
    result: String,
    summary: String,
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
               OR (state IN ('generating', 'validating') \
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
                allow_reparenting, context_json, selected_threads_json, model \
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
                None,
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
    outcomes: Option<&[Value]>,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return;
    };
    let outcomes_json = outcomes.map_or_else(Vec::new, ToOwned::to_owned);
    let _ = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'failed', error_code = $4, diagnostics_json = $5, \
             operations_json = '[]'::jsonb, candidate_digest = NULL, candidate_body = NULL, \
             duration_delta_frames = 0, \
             outcomes_json = CASE WHEN $6 THEN $7 ELSE outcomes_json END, \
             updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('generating', 'validating') \
           AND attempts = $8 AND claimed_at = $9",
    )
    .bind(tenant.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(error_code)
    .bind(json!(&diagnostics))
    .bind(outcomes.is_some())
    .bind(json!(&outcomes_json))
    .bind(claim.attempts)
    .bind(claim.claimed_at)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

async fn record_usage(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    provider_family: &str,
    model: &str,
    usage: TokenUsage,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return;
    };
    let side = SideUsage {
        agent_id: None,
        is_incognito: false,
        provider_family,
        catalog_model: model,
        purpose: UsagePurpose::PrismMotionProposal,
        cost_micro_usd: 0,
    };
    if record_side_usage(&mut tx, side, usage).await.is_err() || tx.commit().await.is_err() {
        tracing::warn!("motion proposal usage not recorded");
    }
}

fn extract_json_object(reply: &str) -> Option<String> {
    let unwrapped = agents_sandbox::artifact_tags::unwrap_fence(reply.trim());
    let trimmed = unwrapped.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end < start {
        return None;
    }
    trimmed.get(start..=end).map(ToOwned::to_owned)
}

fn restore_value(value: &mut Value, placeholders: &Placeholders) {
    match value {
        Value::String(text) => {
            *text = placeholders.restore(text);
        }
        Value::Array(items) => {
            for item in items {
                restore_value(item, placeholders);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                restore_value(item, placeholders);
            }
        }
        _ => {}
    }
}

fn validate_outcomes(
    outcomes: Vec<ModelOutcome>,
    selected: &[StoredSelectedThread],
) -> Result<Vec<ModelOutcome>, CandidateError> {
    let selected_ids: BTreeMap<Uuid, ()> =
        selected.iter().map(|thread| (thread.root_id, ())).collect();
    let mut by_root: BTreeMap<Uuid, ModelOutcome> = BTreeMap::new();
    for mut outcome in outcomes {
        if !selected_ids.contains_key(&outcome.root_id) {
            return Err(CandidateError {
                error_code: "motion_invalid",
                diagnostics: vec![
                    "The model returned an outcome for an unselected thread.".to_owned(),
                ],
            });
        }
        if !matches!(
            outcome.result.as_str(),
            "addressed" | "clarify" | "conflict" | "unsupported"
        ) {
            return Err(CandidateError {
                error_code: "motion_invalid",
                diagnostics: vec!["The model returned an unknown thread disposition.".to_owned()],
            });
        }
        outcome.summary = outcome.summary.trim().chars().take(1000).collect();
        if by_root.insert(outcome.root_id, outcome).is_some() {
            return Err(CandidateError {
                error_code: "motion_invalid",
                diagnostics: vec!["The model returned duplicate outcomes for a thread.".to_owned()],
            });
        }
    }
    if by_root.len() != selected.len() {
        return Err(CandidateError {
            error_code: "motion_invalid",
            diagnostics: vec![
                "The model did not return an outcome for every selected thread.".to_owned(),
            ],
        });
    }
    Ok(selected
        .iter()
        .filter_map(|thread| by_root.remove(&thread.root_id))
        .collect())
}

#[allow(
    clippy::too_many_arguments,
    reason = "fenced write needs the proposal identity, claim fence and outcome payload"
)]
async fn finish_ready(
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
         SET state = 'ready', operations_json = $6, outcomes_json = $7, \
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

fn outcome_values(outcomes: &[ModelOutcome]) -> Vec<Value> {
    outcomes
        .iter()
        .map(|outcome| {
            json!({
                "rootId": outcome.root_id,
                "result": outcome.result,
                "summary": outcome.summary,
            })
        })
        .collect()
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
    outcomes: Option<&[Value]>,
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
        outcomes,
    )
    .await;
    ProposalRunOutcome::Failed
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
    let tenant_uuid = tenant.as_uuid();
    let (version, ai_policy) = {
        let mut tx = pool
            .begin_tenant(tenant, Some(user))
            .await
            .map_err(|_| "internal")?;
        let version: Option<(String, String)> = sqlx::query_as(
            "SELECT body_content, content_sha256 FROM prism_versions \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(tenant_uuid)
        .bind(prism_id)
        .bind(work.base_version)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| "internal")?;
        let ai_policy = AiPolicyStore::get(&mut tx).await.ok();
        tx.commit().await.map_err(|_| "internal")?;
        (version, ai_policy)
    };
    let Some((base_body, source_sha256)) = version else {
        return Ok(fail_generation(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            claim,
            "not_found",
            "The base version is no longer available.",
            None,
        )
        .await);
    };
    let Some(ai_policy) = ai_policy else {
        return Ok(fail_generation(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            claim,
            "internal",
            "The workspace privacy policy could not be loaded.",
            None,
        )
        .await);
    };
    let policy = CompiledPolicy::compile(&ai_policy.policy.pii).map_err(|_| "internal")?;
    let selected: Vec<StoredSelectedThread> =
        serde_json::from_value(work.selected_threads_json.clone()).map_err(|_| "internal")?;
    let base_scene = agents_prism::validate_scene(
        base_body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: motion_max_schema(),
        },
    )
    .map_err(|_| "internal")?;
    let plan = build_scope_plan(&base_scene, &selected, &work.scope).map_err(|_| "internal")?;
    let context_text = serde_json::to_string(&work.context_json).map_err(|_| "internal")?;
    let user_prompt = format!(
        "Plan scoped Motion edits from the selected review threads.\n\n<proposal_context>\n{context_text}\n</proposal_context>"
    );
    let mut placeholders = Placeholders::default();
    let masked_prompt = pseudonymize_with(&policy, &mut placeholders, &user_prompt);
    let model = work.model.clone().unwrap_or_default();
    let Some(base_url) = llm.base_url.as_deref() else {
        return Ok(fail_generation(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            claim,
            "unavailable",
            "No model is configured for this workspace.",
            None,
        )
        .await);
    };
    let provider_family = detect_provider_family(base_url);
    let mut builder = LlmClient::builder().deadlines(llm.deadlines);
    if is_loopback_base_url(base_url) {
        builder = builder.allow_loopback_for_tests();
    }
    let client = builder.build();
    let mut request = LlmRequest::new(
        provider_family,
        &model,
        base_url,
        llm.api_key.as_deref().unwrap_or(""),
    );
    request
        .messages
        .push(json!({"role": "system", "content": GENERATION_SYSTEM_PROMPT}));
    request
        .messages
        .push(json!({"role": "user", "content": masked_prompt}));
    let mut stream = client.stream(request, Cancel::never());
    let mut text = String::new();
    let mut usage: Option<TokenUsage> = None;
    let whole = tokio::time::timeout(GENERATION_TIMEOUT, async {
        while let Some(delta) = stream.next_delta().await {
            match delta {
                Ok(LlmDelta::Text(part)) => {
                    if text.len().saturating_add(part.len()) > MAX_MODEL_REPLY_BYTES {
                        return false;
                    }
                    text.push_str(&part);
                }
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
        record_usage(pool, tenant, user, provider_family, &model, usage).await;
    }
    if !whole {
        return Ok(fail_generation(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            claim,
            "unavailable",
            "The model reply was interrupted.",
            None,
        )
        .await);
    }
    let Some(raw_json) = extract_json_object(&text) else {
        return Ok(fail_generation(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            claim,
            "motion_invalid",
            "The model did not return a JSON proposal.",
            None,
        )
        .await);
    };
    let mut reply_value: Value = match serde_json::from_str(&raw_json) {
        Ok(value) => value,
        Err(_) => {
            return Ok(fail_generation(
                pool,
                tenant,
                user,
                prism_id,
                proposal_id,
                claim,
                "motion_invalid",
                "The model did not return a valid JSON proposal.",
                None,
            )
            .await);
        }
    };
    restore_value(&mut reply_value, &placeholders);
    let reply: ModelReply = match serde_json::from_value(reply_value) {
        Ok(reply) => reply,
        Err(_) => {
            return Ok(fail_generation(
                pool,
                tenant,
                user,
                prism_id,
                proposal_id,
                claim,
                "motion_invalid",
                "The model reply did not match the proposal schema.",
                None,
            )
            .await);
        }
    };
    let outcomes = match validate_outcomes(reply.outcomes, &selected) {
        Ok(outcomes) => outcomes,
        Err(error) => {
            return Ok(fail_generation(
                pool,
                tenant,
                user,
                prism_id,
                proposal_id,
                claim,
                error.error_code,
                error
                    .diagnostics
                    .first()
                    .map_or("The model reply could not be validated.", String::as_str),
                None,
            )
            .await);
        }
    };
    if outcomes.iter().any(|outcome| outcome.result == "conflict") {
        let finished =
            finish_needs_input(pool, tenant, user, prism_id, proposal_id, claim, &outcomes).await?;
        return Ok(if finished {
            ProposalRunOutcome::NeedsInput
        } else {
            ProposalRunOutcome::Superseded
        });
    }
    let flags = ProposalFlags {
        allow_duration_change: work.allow_duration_change,
        allow_asset_replacement: work.allow_asset_replacement,
        allow_reparenting: work.allow_reparenting,
    };
    if let Err(error) = check_operation_shapes(&reply.operations, flags) {
        mark_failed(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            claim,
            error.error_code,
            error.diagnostics,
            Some(&outcome_values(&outcomes)),
        )
        .await;
        return Ok(ProposalRunOutcome::Failed);
    }
    if let Err(error) = check_approved_assets(pool, tenant, user, &reply.operations).await {
        mark_failed(
            pool,
            tenant,
            user,
            prism_id,
            proposal_id,
            claim,
            error.error_code,
            error.diagnostics,
            Some(&outcome_values(&outcomes)),
        )
        .await;
        return Ok(ProposalRunOutcome::Failed);
    }
    let outcome_json = outcome_values(&outcomes);
    match prepare_candidate(
        &base_scene,
        &reply.operations,
        &plan,
        flags,
        prism_id,
        work.base_version,
        &source_sha256,
        &selected,
    ) {
        Ok(candidate) => {
            let finished = finish_ready(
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
            Ok(if finished {
                ProposalRunOutcome::Ready
            } else {
                ProposalRunOutcome::Superseded
            })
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
                Some(&outcome_json),
            )
            .await;
            Ok(ProposalRunOutcome::Failed)
        }
    }
}
