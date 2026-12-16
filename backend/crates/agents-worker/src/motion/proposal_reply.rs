//! Model reply parsing and validation for Motion edit proposals.

use std::collections::BTreeMap;

use agents_db::DbPool;
use agents_guard::Placeholders;
use agents_kernel::{TenantId, UserId};
use agents_motion::schema::Scene;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::proposal_assets::check_approved_assets;
use super::proposal_scope::{ScopePlan, StoredSelectedThread};
use super::proposal_validate::{
    CandidateError, PreparedCandidate, ProposalFlags, check_operation_shapes, prepare_candidate,
};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ModelReply {
    #[serde(default)]
    pub(super) operations: Vec<Value>,
    pub(super) outcomes: Vec<ModelOutcome>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ModelOutcome {
    pub(super) root_id: Uuid,
    pub(super) result: String,
    pub(super) summary: String,
}

pub(super) enum ReplyValidation {
    Ready {
        candidate: PreparedCandidate,
        outcomes: Vec<ModelOutcome>,
    },
    NeedsInput {
        outcomes: Vec<ModelOutcome>,
    },
}

pub(super) struct ReplyValidationContext<'a> {
    pub(super) placeholders: &'a Placeholders,
    pub(super) selected: &'a [StoredSelectedThread],
    pub(super) base_scene: &'a Scene,
    pub(super) plan: &'a ScopePlan,
    pub(super) flags: ProposalFlags,
    pub(super) pool: &'a DbPool,
    pub(super) tenant: TenantId,
    pub(super) user: UserId,
    pub(super) prism_id: Uuid,
    pub(super) base_version: i32,
    pub(super) source_sha256: &'a str,
}

fn motion_invalid(diagnostic: &str) -> CandidateError {
    CandidateError {
        error_code: "motion_invalid",
        diagnostics: vec![diagnostic.to_owned()],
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

/// Parses one reply and validates its outcomes, operations, asset checks and candidate scope.
///
/// # Errors
/// Returns a caller-safe validation failure the repair pass may show back to the model.
pub(super) async fn validate_reply(
    text: &str,
    context: &ReplyValidationContext<'_>,
) -> Result<ReplyValidation, CandidateError> {
    let Some(raw_json) = extract_json_object(text) else {
        return Err(motion_invalid("The model did not return a JSON proposal."));
    };
    let mut reply_value: Value = serde_json::from_str(&raw_json)
        .map_err(|_| motion_invalid("The model did not return a valid JSON proposal."))?;
    restore_value(&mut reply_value, context.placeholders);
    let reply: ModelReply = serde_json::from_value(reply_value)
        .map_err(|_| motion_invalid("The model reply did not match the proposal schema."))?;
    let outcomes = validate_outcomes(reply.outcomes, context.selected)?;
    if outcomes.iter().any(|outcome| outcome.result == "conflict") {
        return Ok(ReplyValidation::NeedsInput { outcomes });
    }
    check_operation_shapes(&reply.operations, context.flags)?;
    check_approved_assets(
        context.pool,
        context.tenant,
        context.user,
        &reply.operations,
    )
    .await?;
    let candidate = prepare_candidate(
        context.base_scene,
        &reply.operations,
        context.plan,
        context.flags,
        context.prism_id,
        context.base_version,
        context.source_sha256,
        context.selected,
    )?;
    Ok(ReplyValidation::Ready {
        candidate,
        outcomes,
    })
}
