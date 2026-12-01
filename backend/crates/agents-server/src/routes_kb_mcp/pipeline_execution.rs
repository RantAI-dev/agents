//! Bridges asynchronous tenant authorization, real KB search, and live MCP dispatch
//! to the deterministic pipeline state machine (`agents-pipeline`).
//!
//! Every DB auth check runs in a short `TenantTx`, while real `kb_search` and `mcp:<tool>`
//! I/O executes strictly outside Postgres transactions.

use agents_auth::sessions::Principal;
use agents_core::authz::AuthzDecision;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, RbacStore};
use agents_kb::KbScope;
use agents_kernel::{ApiError, ErrorCode, RunId, TenantId, UserId};
use agents_pipeline::{
    AdvanceOutcome, ApprovalRecord, PipelineEngine, PipelineError, PipelineRunState,
    PipelineStatus, PipelineStepDef, PipelineStepStatus, ReauthChecker, StepExecutor,
};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::dto::{PipelineStepDto, PipelineStepStateDto};
use super::kb_remote::{HybridSearchOptions, hybrid_kb_search};
use super::retrieval::resolve_authorized_kb_scope;
use super::{not_found, visible_resource_ids};
use crate::AppState;
use crate::routes_prisms_billing::shared::{authorize, resource_request, tenant_tx};
use crate::routes_workspace::common::internal;
use crate::routes_workspace::mcp_dispatch::{
    AuthorizedMcpTool, McpDispatchOutcome, dispatch_mcp_tool_pipeline,
};

pub(super) fn definitions(steps: &[PipelineStepDto]) -> Vec<PipelineStepDef> {
    let empty = json!({});
    let default_hash = agents_mcp::compute_schema_hash(&empty);
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| PipelineStepDef {
            index: step
                .index
                .unwrap_or_else(|| u8::try_from(index).unwrap_or(u8::MAX)),
            name: step.name.clone(),
            tool_name: step.tool_name.clone(),
            requires_approval: step.requires_approval.unwrap_or(false),
            schema_sha256: step
                .schema_sha256
                .clone()
                .unwrap_or_else(|| default_hash.clone()),
            args_hash: step
                .args_hash
                .clone()
                .unwrap_or_else(|| default_hash.clone()),
        })
        .collect()
}

async fn active_epoch(tx: &mut TenantTx<'_>, actor: UserId) -> Result<Option<i32>, ApiError> {
    sqlx::query_scalar(
        "SELECT authz_epoch FROM tenant_memberships WHERE user_id = $1 AND status = 'active'",
    )
    .bind(actor.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

struct StepAuthorization {
    tenant: TenantId,
    actor: UserId,
    epoch: i32,
    index: u8,
    decision: AuthzDecision,
}

impl ReauthChecker for StepAuthorization {
    fn check_execution_auth(
        &self,
        tenant: TenantId,
        actor: UserId,
        epoch: i32,
        step: &PipelineStepDef,
    ) -> AuthzDecision {
        if (tenant, actor, epoch, step.index) == (self.tenant, self.actor, self.epoch, self.index) {
            self.decision
        } else {
            AuthzDecision::DenyNotFound
        }
    }
}

struct PrecomputedStepExecutor {
    outcome: Result<Value, String>,
}

impl StepExecutor for PrecomputedStepExecutor {
    fn execute_step(
        &self,
        _step: &PipelineStepDef,
        _prior_outputs: &[Value],
    ) -> Result<Value, String> {
        self.outcome.clone()
    }
}

fn step_input_text(prior_outputs: &[Value], initial_input: Option<&str>, fallback: &str) -> String {
    if let Some(last) = prior_outputs.last() {
        if let Some(s) = last.as_str()
            && !s.trim().is_empty()
        {
            return s.trim().to_owned();
        }
        if let Some(summary) = last.get("summary").and_then(Value::as_str)
            && !summary.trim().is_empty()
        {
            return summary.trim().to_owned();
        }
        if let Ok(raw) = serde_json::to_string(last) {
            return raw.chars().take(1000).collect();
        }
    }
    if let Some(text) = initial_input.map(str::trim).filter(|s| !s.is_empty()) {
        return text.chars().take(1000).collect();
    }
    fallback.to_owned()
}

async fn lookup_visible_mcp_tool_by_name(
    state: &AppState,
    principal: &Principal,
    tool_name: &str,
) -> Result<Option<AuthorizedMcpTool>, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let servers =
        visible_resource_ids(&mut tx, principal.user_id, "mcp", "mcp_server", &[]).await?;
    if servers.is_empty() {
        tx.commit().await.map_err(|_| internal())?;
        return Ok(None);
    }
    type Row = (Uuid, Uuid, String, String, String, Value);
    let row: Option<Row> = sqlx::query_as(
        "SELECT t.id, s.id, s.name, t.tool_name, t.description, t.input_schema \
         FROM mcp_tools t \
         JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
         WHERE t.tool_name = $1 AND s.id = ANY($2) AND s.is_enabled = true \
           AND t.approval_policy <> 'disabled' \
         ORDER BY t.id ASC LIMIT 1",
    )
    .bind(tool_name)
    .bind(&servers)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;

    Ok(row.map(
        |(tool_id, server_id, server_name, t_name, description, input_schema)| AuthorizedMcpTool {
            tool_id,
            server_id,
            server_name,
            alias_name: t_name.clone(),
            tool_name: t_name,
            description,
            input_schema,
        },
    ))
}

enum RealStepResult {
    Output(Result<Value, String>),
    AwaitingMcpApproval(Value),
}

async fn run_real_step(
    state: &AppState,
    principal: &Principal,
    step: &PipelineStepDef,
    prior_outputs: &[Value],
    initial_input: Option<&str>,
) -> RealStepResult {
    match step.tool_name.as_str() {
        "echo" => {
            let out = prior_outputs
                .last()
                .cloned()
                .or_else(|| {
                    initial_input
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| json!(s))
                })
                .unwrap_or_else(|| json!(step.name));
            RealStepResult::Output(Ok(out))
        }
        "kb_search" => {
            let query = step_input_text(prior_outputs, initial_input, &step.name);
            let scope = match async {
                let mut tx = tenant_tx(state, principal).await?;
                let scope =
                    resolve_authorized_kb_scope(&mut tx, principal.user_id, &KbScope::AllVisible)
                        .await?;
                tx.commit().await.map_err(|_| internal())?;
                Ok::<_, ApiError>(scope)
            }
            .await
            {
                Ok(s) => s,
                Err(_) => {
                    return RealStepResult::Output(Err("Failed to resolve KB scope".to_owned()));
                }
            };
            if scope.is_empty() {
                return RealStepResult::Output(Ok(json!({ "query": query, "hits": [] })));
            }
            match hybrid_kb_search(
                state,
                principal,
                &scope,
                &HybridSearchOptions {
                    query: query.clone(),
                    limit: 5,
                    ..HybridSearchOptions::default()
                },
            )
            .await
            {
                Ok(res) => RealStepResult::Output(Ok(json!({
                    "query": query,
                    "backend": res.backend,
                    "hits": res.hits,
                    "summary": res.hits.first().map(|h| h.snippet.clone()).unwrap_or_default(),
                }))),
                Err(_) => RealStepResult::Output(Err("KB search step failed".to_owned())),
            }
        }
        tool_spec if tool_spec.starts_with("mcp:") => {
            let mcp_name = tool_spec.trim_start_matches("mcp:").trim();
            if mcp_name.is_empty() {
                return RealStepResult::Output(Err("Empty MCP tool name".to_owned()));
            }
            let tool = match lookup_visible_mcp_tool_by_name(state, principal, mcp_name).await {
                Ok(Some(t)) => t,
                Ok(None) => {
                    return RealStepResult::Output(Err(format!(
                        "Authorized MCP tool '{mcp_name}' not found"
                    )));
                }
                Err(_) => {
                    return RealStepResult::Output(Err("Failed to resolve MCP tool".to_owned()));
                }
            };
            let input_text = step_input_text(prior_outputs, initial_input, &step.name);
            let args = json!({ "input": input_text });
            match dispatch_mcp_tool_pipeline(state, principal, &tool, &args).await {
                McpDispatchOutcome::Executed {
                    ok,
                    payload,
                    summary,
                } => {
                    if ok {
                        RealStepResult::Output(Ok(payload))
                    } else {
                        RealStepResult::Output(Err(summary))
                    }
                }
                McpDispatchOutcome::ApprovalRequired {
                    approval_request, ..
                } => RealStepResult::AwaitingMcpApproval(approval_request),
            }
        }
        _ => RealStepResult::Output(Err("Pipeline tool is unavailable".to_owned())),
    }
}

/// Executes a pipeline strictly outside any long-lived DB transaction, performing short
/// per-step `TenantTx` authorization re-checks before each step advances.
#[allow(
    clippy::too_many_arguments,
    reason = "explicit pipeline execution inputs"
)]
pub(super) async fn execute_real(
    state: &AppState,
    principal: &Principal,
    pipeline_id: Uuid,
    version: i32,
    defs: &[PipelineStepDef],
    approved: &[usize],
    initial_input: Option<&str>,
    required_access: AccessLevel,
) -> Result<PipelineRunState, ApiError> {
    let epoch = {
        let mut tx = tenant_tx(state, principal).await?;
        let ep = active_epoch(&mut tx, principal.user_id)
            .await?
            .ok_or_else(not_found)?;
        tx.commit().await.map_err(|_| internal())?;
        ep
    };
    let version = u32::try_from(version).map_err(|_| internal())?;
    let mut run = PipelineRunState::new(
        RunId::new(),
        principal.tenant_id,
        principal.user_id,
        epoch,
        version,
        defs.len(),
    );
    let authz = resource_request(
        principal.user_id,
        "pipelines",
        "pipeline",
        pipeline_id,
        "run",
        required_access,
    );
    for (index, step) in defs.iter().enumerate() {
        let decision = {
            let mut tx = tenant_tx(state, principal).await?;
            let dec = if active_epoch(&mut tx, principal.user_id).await? == Some(epoch) {
                RbacStore::authorize(&mut tx, &authz)
                    .await
                    .map_err(|_| internal())?
            } else {
                AuthzDecision::DenyNotFound
            };
            tx.commit().await.map_err(|_| internal())?;
            dec
        };
        let is_mcp_step = step.tool_name.starts_with("mcp:");
        let approved_here = approved.contains(&index);
        // For MCP steps, approval is enforced via real single-use `mcp_approvals` inside
        // `dispatch_mcp_tool` rather than trusting caller-supplied `approved_step_indices`.
        let approval =
            (step.requires_approval && (approved_here || is_mcp_step)).then(|| ApprovalRecord {
                tenant_id: run.tenant_id,
                actor_id: run.actor_id,
                resource_version: run.resource_version,
                tool_schema_sha256: step.schema_sha256.clone(),
                args_hash: step.args_hash.clone(),
                approved_at: Utc::now(),
            });

        let should_run_step =
            decision == AuthzDecision::Allow && (!step.requires_approval || approval.is_some());

        let precomputed = if should_run_step {
            let prior_outputs: Vec<Value> = run
                .steps
                .iter()
                .take(index)
                .filter_map(|s| s.output.clone())
                .collect();
            match run_real_step(state, principal, step, &prior_outputs, initial_input).await {
                RealStepResult::Output(outcome) => outcome,
                RealStepResult::AwaitingMcpApproval(approval_req) => {
                    if let Some(slot) = run.steps.get_mut(index) {
                        slot.status = PipelineStepStatus::AwaitingApproval;
                        slot.output = Some(json!({ "approvalRequest": approval_req }));
                    }
                    run.status = PipelineStatus::AwaitingApproval;
                    break;
                }
            }
        } else {
            Err("Step skipped".to_owned())
        };

        let checker = StepAuthorization {
            tenant: run.tenant_id,
            actor: run.actor_id,
            epoch,
            index: step.index,
            decision,
        };
        let executor = PrecomputedStepExecutor {
            outcome: precomputed,
        };
        // Each advance sees only the approved prefix, so its approval cannot unlock the next step.
        let prefix = defs.get(..=index).ok_or_else(internal)?;
        let tail = run.steps.split_off(index + 1);
        let result =
            PipelineEngine.advance(&mut run, prefix, approval.as_ref(), &checker, &executor);
        run.steps.extend(tail);
        match result {
            Ok(AdvanceOutcome::RunSucceeded { .. }) if index + 1 < defs.len() => {
                run.status = PipelineStatus::Running;
            }
            Ok(_) | Err(PipelineError::AuthorizationRevoked | PipelineError::StepFailed { .. }) => {
                break;
            }
            Err(_) => return Err(internal()),
        }
    }
    Ok(run)
}

/// Runs an authorized pipeline bound to an agent from within the agentic tool loop,
/// persisting its `pipeline_runs` row and returning a compact structured output.
pub(crate) async fn run_bound_pipeline(
    state: &AppState,
    principal: &Principal,
    pipeline_id: Uuid,
    input: Option<&str>,
) -> Result<(bool, String, Value), ApiError> {
    let (steps, version): (Vec<PipelineStepDto>, i32) = {
        let mut tx = tenant_tx(state, principal).await?;
        let req = resource_request(
            principal.user_id,
            "pipelines",
            "pipeline",
            pipeline_id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;
        let (steps, version): (Jsonb<Vec<PipelineStepDto>>, i32) = sqlx::query_as(
            "SELECT steps_json, version FROM pipelines WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(pipeline_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(not_found)?;
        tx.commit().await.map_err(|_| internal())?;
        (steps.0, version)
    };

    let defs = definitions(&steps);
    PipelineEngine::validate_definitions(&defs).map_err(|_| internal())?;
    let run = execute_real(
        state,
        principal,
        pipeline_id,
        version,
        &defs,
        &[],
        input,
        AccessLevel::View,
    )
    .await?;
    let run_id = run.run_id.as_uuid();
    let status = run_status(run.status);
    let ok = run.status == PipelineStatus::Succeeded;
    let states = step_states(run);

    // Persist audit trail row in `pipeline_runs`.
    if let Ok(mut tx) = tenant_tx(state, principal).await {
        let _ = sqlx::query(
            "INSERT INTO pipeline_runs \
             (id, tenant_id, pipeline_id, actor_user_id, status, step_states_json) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(run_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(pipeline_id)
        .bind(principal.user_id.as_uuid())
        .bind(status)
        .bind(Jsonb(&states))
        .execute(tx.conn())
        .await;
        let _ = tx.commit().await;
    }

    let summary = format!("Pipeline {status} ({} steps)", states.len());
    let payload = json!({
        "runId": run_id,
        "pipelineId": pipeline_id,
        "status": status,
        "stepStates": states,
    });
    Ok((ok, summary, payload))
}

pub(super) fn run_status(status: PipelineStatus) -> &'static str {
    match status {
        PipelineStatus::Pending => "pending",
        PipelineStatus::AwaitingApproval => "awaiting_approval",
        PipelineStatus::Running => "running",
        PipelineStatus::Succeeded => "succeeded",
        PipelineStatus::Failed => "failed",
        PipelineStatus::Cancelled => "cancelled",
    }
}

pub(super) fn step_states(run: PipelineRunState) -> Vec<PipelineStepStateDto> {
    run.steps
        .into_iter()
        .map(|step| PipelineStepStateDto {
            index: step.index,
            status: match step.status {
                PipelineStepStatus::Pending => "pending",
                PipelineStepStatus::AwaitingApproval => "awaiting_approval",
                PipelineStepStatus::Running => "running",
                PipelineStepStatus::Succeeded => "succeeded",
                PipelineStepStatus::Failed => "failed",
                PipelineStepStatus::Cancelled => "cancelled",
            }
            .to_owned(),
            output: step.output,
        })
        .collect()
}
