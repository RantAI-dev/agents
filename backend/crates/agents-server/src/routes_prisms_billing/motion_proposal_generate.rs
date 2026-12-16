//! Background generation, model call, parsing and validation for Motion edit proposals.

use std::collections::BTreeMap;
use std::time::Duration;

use agents_auth::sessions::ActorRef;
use agents_db::ai_policy::AiPolicyStore;
use agents_guard::Placeholders;
use agents_kernel::{ApiError, ErrorCode};
use agents_llm::TokenUsage;
use agents_llm::client::{Cancel, LlmDelta};
use agents_prompts::{PromptId, prompt};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::motion_proposal_assets::check_approved_assets;
use super::motion_proposal_scope::{StoredSelectedThread, build_scope_plan};
use super::motion_proposal_validate::{
    CandidateError, ProposalFlags, check_operation_shapes, prepare_candidate,
};
use super::prism_save_helpers::motion_max_schema;
use super::shared::tenant_tx_for_actor;
use crate::AppState;
use crate::routes_workspace::chat_guard::{compiled_policy, pseudonymize_source};
use crate::routes_workspace::chat_replies::build_llm_request;
use crate::routes_workspace::usage::{SideUsage, UsagePurpose, record_side_usage};

const GENERATION_SYSTEM_PROMPT: &str = prompt(PromptId::PrismMotionProposal).text;
const GENERATION_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_MODEL_REPLY_BYTES: usize = 1_048_576;
pub(crate) const RETRY_AFTER_MS: i64 = 1_000;

#[derive(Debug, Clone, sqlx::FromRow)]
struct WorkRow {
    state: String,
    base_version: i32,
    scope: String,
    allow_duration_change: bool,
    allow_asset_replacement: bool,
    allow_reparenting: bool,
    context_json: Value,
    selected_threads_json: Value,
    model: Option<String>,
    expires_now: bool,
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

fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

pub(crate) fn spawn_generation(
    state: AppState,
    actor: ActorRef,
    prism_id: Uuid,
    proposal_id: Uuid,
) {
    tokio::spawn(async move {
        if let Err(error) = run_generation(&state, actor, prism_id, proposal_id).await {
            tracing::warn!(
                tenant_id = %actor.tenant_id.as_uuid(),
                prism_id = %prism_id,
                proposal_id = %proposal_id,
                error = error.code.as_str(),
                "motion proposal generation failed"
            );
            mark_failed(
                &state,
                actor,
                prism_id,
                proposal_id,
                "internal",
                vec!["The proposal could not be generated.".to_owned()],
                None,
            )
            .await;
        }
    });
}

async fn mark_failed(
    state: &AppState,
    actor: ActorRef,
    prism_id: Uuid,
    proposal_id: Uuid,
    error_code: &str,
    diagnostics: Vec<String>,
    outcomes: Option<&[Value]>,
) {
    let Ok(mut tx) = tenant_tx_for_actor(state, &actor).await else {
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
           AND state IN ('queued', 'generating', 'validating')",
    )
    .bind(actor.tenant_id.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(error_code)
    .bind(json!(&diagnostics))
    .bind(outcomes.is_some())
    .bind(json!(&outcomes_json))
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

async fn record_usage(
    state: &AppState,
    actor: ActorRef,
    provider_family: &str,
    model: &str,
    usage: TokenUsage,
) {
    let Ok(mut tx) = tenant_tx_for_actor(state, &actor).await else {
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

async fn finish_ready(
    state: &AppState,
    actor: ActorRef,
    prism_id: Uuid,
    proposal_id: Uuid,
    candidate: &super::motion_proposal_validate::PreparedCandidate,
    outcomes: &[ModelOutcome],
) -> Result<(), ApiError> {
    let mut tx = tenant_tx_for_actor(state, &actor).await?;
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
         SET state = 'ready', operations_json = $4, outcomes_json = $5, \
             candidate_digest = $6, candidate_body = $7, duration_delta_frames = $8, \
             affected_scope_json = $9, diagnostics_json = '[]'::jsonb, error_code = NULL, \
             updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('generating', 'validating') AND expires_at > now()",
    )
    .bind(actor.tenant_id.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(json!(&candidate.operations))
    .bind(json!(&outcomes_json))
    .bind(&candidate.candidate_digest)
    .bind(&candidate.candidate_body)
    .bind(candidate.duration_delta_frames)
    .bind(&candidate.affected_scope)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    if updated.rows_affected() == 0 {
        let _ = tx.rollback().await;
        return Ok(());
    }
    for outcome in outcomes {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposal_roots SET outcome = $4, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 AND root_id = $5",
        )
        .bind(actor.tenant_id.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(&outcome.result)
        .bind(outcome.root_id)
        .execute(tx.conn())
        .await;
    }
    tx.commit().await.map_err(|_| internal())
}

async fn finish_needs_input(
    state: &AppState,
    actor: ActorRef,
    prism_id: Uuid,
    proposal_id: Uuid,
    outcomes: &[ModelOutcome],
) -> Result<(), ApiError> {
    let mut tx = tenant_tx_for_actor(state, &actor).await?;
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
    let _ = sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'needs_input', operations_json = '[]'::jsonb, outcomes_json = $4, \
             candidate_digest = NULL, candidate_body = NULL, duration_delta_frames = 0, \
             error_code = 'conflict', \
             diagnostics_json = '[\"Conflicting feedback needs an editor decision.\"]'::jsonb, \
             updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND state IN ('generating', 'validating')",
    )
    .bind(actor.tenant_id.as_uuid())
    .bind(prism_id)
    .bind(proposal_id)
    .bind(json!(&outcomes_json))
    .execute(tx.conn())
    .await;
    for outcome in outcomes {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposal_roots SET outcome = $4, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND proposal_id = $3 AND root_id = $5",
        )
        .bind(actor.tenant_id.as_uuid())
        .bind(prism_id)
        .bind(proposal_id)
        .bind(&outcome.result)
        .bind(outcome.root_id)
        .execute(tx.conn())
        .await;
    }
    tx.commit().await.map_err(|_| internal())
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

async fn run_generation(
    state: &AppState,
    actor: ActorRef,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<(), ApiError> {
    let tenant = actor.tenant_id.as_uuid();
    let mut tx = tenant_tx_for_actor(state, &actor).await?;
    let work: Option<WorkRow> = sqlx::query_as(
        "SELECT state, base_version, scope, allow_duration_change, allow_asset_replacement, \
                allow_reparenting, context_json, selected_threads_json, model, \
                (expires_at <= now()) AS expires_now \
         FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR UPDATE",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some(work) = work else {
        return Ok(());
    };
    if work.state != "queued" {
        tx.commit().await.map_err(|_| internal())?;
        return Ok(());
    }
    if work.expires_now {
        let _ = sqlx::query(
            "UPDATE prism_motion_proposals SET state = 'expired', updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3",
        )
        .bind(tenant)
        .bind(prism_id)
        .bind(proposal_id)
        .execute(tx.conn())
        .await;
        tx.commit().await.map_err(|_| internal())?;
        return Ok(());
    }
    let claimed = sqlx::query(
        "UPDATE prism_motion_proposals SET state = 'generating', updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND state = 'queued'",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(proposal_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    if claimed.rows_affected() == 0 {
        tx.commit().await.map_err(|_| internal())?;
        return Ok(());
    }
    let version: Option<(String, String)> = sqlx::query_as(
        "SELECT body_content, content_sha256 FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant)
    .bind(prism_id)
    .bind(work.base_version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let ai_policy = AiPolicyStore::get(&mut tx).await.ok();
    tx.commit().await.map_err(|_| internal())?;
    let Some((base_body, source_sha256)) = version else {
        mark_failed(
            state,
            actor,
            prism_id,
            proposal_id,
            "not_found",
            vec!["The base version is no longer available.".to_owned()],
            None,
        )
        .await;
        return Ok(());
    };
    let Some(ai_policy) = ai_policy else {
        mark_failed(
            state,
            actor,
            prism_id,
            proposal_id,
            "internal",
            vec!["The workspace privacy policy could not be loaded.".to_owned()],
            None,
        )
        .await;
        return Ok(());
    };
    let policy = compiled_policy(state, actor.tenant_id, &ai_policy).map_err(|_| internal())?;
    let selected: Vec<StoredSelectedThread> =
        serde_json::from_value(work.selected_threads_json.clone()).map_err(|_| internal())?;
    let base_scene = agents_prism::validate_scene(
        base_body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: motion_max_schema(),
        },
    )
    .map_err(|_| internal())?;
    let plan = build_scope_plan(&base_scene, &selected, &work.scope).map_err(|_| internal())?;
    let context_text = serde_json::to_string(&work.context_json).map_err(|_| internal())?;
    let user_prompt = format!(
        "Plan scoped Motion edits from the selected review threads.\n\n<proposal_context>\n{context_text}\n</proposal_context>"
    );
    let mut placeholders = Placeholders::default();
    let masked_prompt = pseudonymize_source(&policy, &mut placeholders, &user_prompt);
    let model = work.model.unwrap_or_default();
    let Some((client, request, provider_family)) = build_llm_request(
        state,
        &masked_prompt,
        &model,
        GENERATION_SYSTEM_PROMPT,
        &[],
        &[],
        &[],
        Some(&policy),
    ) else {
        mark_failed(
            state,
            actor,
            prism_id,
            proposal_id,
            "unavailable",
            vec!["No model is configured for this workspace.".to_owned()],
            None,
        )
        .await;
        return Ok(());
    };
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
        record_usage(state, actor, provider_family, &model, usage).await;
    }
    if !whole {
        mark_failed(
            state,
            actor,
            prism_id,
            proposal_id,
            "unavailable",
            vec!["The model reply was interrupted.".to_owned()],
            None,
        )
        .await;
        return Ok(());
    }
    let Some(raw_json) = extract_json_object(&text) else {
        mark_failed(
            state,
            actor,
            prism_id,
            proposal_id,
            "motion_invalid",
            vec!["The model did not return a JSON proposal.".to_owned()],
            None,
        )
        .await;
        return Ok(());
    };
    let mut reply_value: Value = match serde_json::from_str(&raw_json) {
        Ok(value) => value,
        Err(_) => {
            mark_failed(
                state,
                actor,
                prism_id,
                proposal_id,
                "motion_invalid",
                vec!["The model did not return a valid JSON proposal.".to_owned()],
                None,
            )
            .await;
            return Ok(());
        }
    };
    restore_value(&mut reply_value, &placeholders);
    let reply: ModelReply = match serde_json::from_value(reply_value) {
        Ok(reply) => reply,
        Err(_) => {
            mark_failed(
                state,
                actor,
                prism_id,
                proposal_id,
                "motion_invalid",
                vec!["The model reply did not match the proposal schema.".to_owned()],
                None,
            )
            .await;
            return Ok(());
        }
    };
    let outcomes = match validate_outcomes(reply.outcomes, &selected) {
        Ok(outcomes) => outcomes,
        Err(error) => {
            mark_failed(
                state,
                actor,
                prism_id,
                proposal_id,
                error.error_code,
                error.diagnostics,
                None,
            )
            .await;
            return Ok(());
        }
    };
    if outcomes.iter().any(|outcome| outcome.result == "conflict") {
        finish_needs_input(state, actor, prism_id, proposal_id, &outcomes).await?;
        return Ok(());
    }
    let flags = ProposalFlags {
        allow_duration_change: work.allow_duration_change,
        allow_asset_replacement: work.allow_asset_replacement,
        allow_reparenting: work.allow_reparenting,
    };
    if let Err(error) = check_operation_shapes(&reply.operations, flags) {
        mark_failed(
            state,
            actor,
            prism_id,
            proposal_id,
            error.error_code,
            error.diagnostics,
            Some(&outcome_values(&outcomes)),
        )
        .await;
        return Ok(());
    }
    if let Err(error) = check_approved_assets(state, actor, &reply.operations).await {
        mark_failed(
            state,
            actor,
            prism_id,
            proposal_id,
            error.error_code,
            error.diagnostics,
            Some(&outcome_values(&outcomes)),
        )
        .await;
        return Ok(());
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
            if let Err(error) =
                finish_ready(state, actor, prism_id, proposal_id, &candidate, &outcomes).await
            {
                tracing::warn!(
                    tenant_id = %tenant,
                    prism_id = %prism_id,
                    proposal_id = %proposal_id,
                    error = error.code.as_str(),
                    "motion proposal ready update failed"
                );
            }
        }
        Err(error) => {
            mark_failed(
                state,
                actor,
                prism_id,
                proposal_id,
                error.error_code,
                error.diagnostics,
                Some(&outcome_json),
            )
            .await;
        }
    }
    Ok(())
}
