//! Bridges asynchronous tenant authorization, real KB search, and live MCP dispatch
//! to the durable pipeline run engine (`pipeline_runs`).
//!
//! Every DB auth check runs in a short `TenantTx`, while real `kb_search` and `mcp:<tool>`
//! I/O executes strictly outside Postgres transactions.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kb::KbScope;
use agents_kernel::{ApiError, UserId};
use agents_pipeline::PipelineStepDef;
use serde_json::{Value, json};
use uuid::Uuid;

use super::dto::PipelineStepDto;
use super::hybrid_search::{HybridSearchOptions, hybrid_kb_search};
use super::pipeline_mapping::{MappingContext, evaluate};
use super::retrieval::{AuthorizedKbScope, resolve_authorized_kb_scope};
use super::visible_resource_ids;
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::common::internal;
use crate::routes_workspace::mcp_dispatch::{
    AuthorizedMcpTool, McpDispatchOutcome, dispatch_mcp_tool_pipeline_step,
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

/// True when a step targets a live MCP tool rather than a built-in pipeline primitive.
pub(super) fn is_mcp_step(step: &PipelineStepDto) -> bool {
    step.tool_id.is_some() || step.tool_name.starts_with("mcp:")
}

pub(super) async fn active_epoch(
    tx: &mut TenantTx<'_>,
    actor: UserId,
) -> Result<Option<i32>, ApiError> {
    sqlx::query_scalar(
        "SELECT authz_epoch FROM tenant_memberships WHERE user_id = $1 AND status = 'active'",
    )
    .bind(actor.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

/// The previous step's output, which is the run's initial input for step 0.
fn previous_output<'a>(
    step_outputs: &'a [Option<Value>],
    step_index: usize,
    initial_input: Option<&'a Value>,
) -> Option<&'a Value> {
    match step_index {
        0 => initial_input,
        _ => step_outputs
            .get(step_index.saturating_sub(1))
            .and_then(Option::as_ref),
    }
}

/// The plain-text form of one step's input, for the built-ins that take a query/echo string.
fn default_input_text(prev: Option<&Value>, fallback: &str) -> String {
    if let Some(value) = prev {
        if let Some(text) = value.as_str() {
            if !text.trim().is_empty() {
                return text.trim().to_owned();
            }
        } else {
            if let Some(summary) = value.get("summary").and_then(Value::as_str)
                && !summary.trim().is_empty()
            {
                return summary.trim().to_owned();
            }
            if let Ok(raw) = serde_json::to_string(value) {
                return raw.chars().take(1000).collect();
            }
        }
    }
    fallback.to_owned()
}

/// Intersects the KB narrowings that apply to one step. Each source can only ever remove KBs.
///
/// A source that is present but empty (`Some(&[])`) is a deliberate "no KBs" restriction, not an
/// absent one: intersecting with it yields the empty set. That is what stops a restricted run from
/// widening back to every visible KB after a pause.
fn narrowed_kb_ids(step: &PipelineStepDto, sources: &[Option<&[Uuid]>]) -> Option<Vec<Uuid>> {
    let mut narrowed: Option<Vec<Uuid>> = None;
    let candidates = std::iter::once(step.kb_ids.as_deref()).chain(sources.iter().copied());
    for ids in candidates.flatten() {
        narrowed = Some(match narrowed {
            None => ids.to_vec(),
            Some(current) => current
                .into_iter()
                .filter(|id| ids.contains(id))
                .collect::<Vec<Uuid>>(),
        });
    }
    narrowed
}

/// Resolves one pinned-capable MCP tool: `tool_id` first, `mcp:<name>` only as a fallback.
async fn resolve_mcp_tool(
    state: &AppState,
    principal: &Principal,
    server_id: Option<Uuid>,
    tool_id: Option<Uuid>,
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
    // A pinned `tool_id` resolves that exact authorized tool, so a same-named tool on another
    // server can never be substituted for the one the pipeline author chose.
    let row: Option<Row> = match tool_id {
        Some(tool_id) => {
            sqlx::query_as(
                "SELECT t.id, s.id, s.name, t.tool_name, t.description, t.input_schema \
                 FROM mcp_tools t \
                 JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
                 WHERE t.id = $1 AND ($2::uuid IS NULL OR s.id = $2) AND s.id = ANY($3) \
                   AND s.is_enabled = true AND t.approval_policy <> 'disabled' \
                 LIMIT 1",
            )
            .bind(tool_id)
            .bind(server_id)
            .bind(&servers)
            .fetch_optional(tx.conn())
            .await
        }
        None => {
            sqlx::query_as(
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
        }
    }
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
            policy_override: None,
            agent: None,
        },
    ))
}

pub(super) enum RealStepResult {
    Output(Result<Value, String>),
    /// The live dispatch paused for consent; carries the durable `mcp_invocations` id.
    AwaitingMcpApproval {
        invocation_id: Option<Uuid>,
        approval_request: Value,
    },
}

/// Everything one step execution needs, bundled so the call stays readable.
pub(super) struct StepRunInput<'a> {
    pub step: &'a PipelineStepDto,
    pub def: &'a PipelineStepDef,
    /// The step's own index, so a mapping can address its predecessors precisely.
    pub step_index: usize,
    /// Output of every step that has succeeded, indexed by step index.
    pub step_outputs: &'a [Option<Value>],
    /// The run's initial input, exactly as the caller supplied it (any JSON value).
    pub initial_input: Option<&'a Value>,
    /// The run's persisted KB narrowing: `None` unrestricted, `Some(ids)` restricted (even empty).
    pub run_kb_scope: Option<&'a [Uuid]>,
    /// The chat's already-narrowed scope, when the run came from an agent-bound pipeline.
    pub caller_kb_scope: Option<&'a AuthorizedKbScope>,
    /// Deterministic per-step consent key: `{run_id}:{step_index}`.
    pub origin_call_id: &'a str,
    /// The pipeline step's own `requiresApproval`, composed into the MCP approval policy.
    pub force_approval: bool,
}

/// Executes one step's real I/O. Never holds a transaction across a network call.
pub(super) async fn run_real_step(
    state: &AppState,
    principal: &Principal,
    input: &StepRunInput<'_>,
) -> RealStepResult {
    let StepRunInput {
        step,
        def,
        step_index,
        step_outputs,
        initial_input,
        run_kb_scope,
        caller_kb_scope,
        origin_call_id,
        force_approval,
    } = input;
    let step = *step;
    let prev = previous_output(step_outputs, *step_index, *initial_input);
    let default_text = default_input_text(prev, &def.name);
    // A mapping is evaluated once per attempt, before any dispatch, so the MCP schema validator and
    // the consent binding only ever see concrete values.
    let mapped = step.input_mapping.as_ref().map(|mapping| {
        evaluate(
            mapping,
            &MappingContext {
                input: *initial_input,
                prev,
                steps: step_outputs,
            },
        )
    });
    match def.tool_name.as_str() {
        "echo" if !is_mcp_step(step) => {
            let out = mapped
                .or_else(|| prev.cloned())
                .unwrap_or_else(|| json!(def.name));
            RealStepResult::Output(Ok(out))
        }
        "kb_search" if !is_mcp_step(step) => {
            let query = match mapped {
                Some(Value::String(text)) => text.trim().to_owned(),
                Some(Value::Object(fields)) => fields
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or(default_text.as_str())
                    .trim()
                    .to_owned(),
                Some(_) => {
                    return RealStepResult::Output(Err(
                        "kb_search inputMapping must produce a string or an object with a query"
                            .to_owned(),
                    ));
                }
                None => default_text.clone(),
            };
            if query.is_empty() {
                return RealStepResult::Output(Err(
                    "kb_search inputMapping produced an empty query".to_owned(),
                ));
            }
            let caller_ids = caller_kb_scope.map(|scope| scope.all_local_ids());
            let narrowed = narrowed_kb_ids(step, &[*run_kb_scope, caller_ids.as_deref()]);
            let requested = match narrowed.as_deref() {
                // `Only([])` keeps a disjoint intersection empty instead of widening to visible.
                Some(ids) => KbScope::Only(ids.to_vec()),
                None => KbScope::AllVisible,
            };
            let scope = match async {
                let mut tx = tenant_tx(state, principal).await?;
                let mut resolved =
                    resolve_authorized_kb_scope(&mut tx, principal.user_id, &requested).await?;
                tx.commit().await.map_err(|_| internal())?;
                if let Some(ceiling) = caller_kb_scope {
                    resolved.keep_principals_of(ceiling);
                }
                Ok::<_, ApiError>(resolved)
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
                &principal.actor(),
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
        _ if is_mcp_step(step) => {
            let mcp_name = def.tool_name.trim_start_matches("mcp:").trim();
            let tool =
                match resolve_mcp_tool(state, principal, step.server_id, step.tool_id, mcp_name)
                    .await
                {
                    Ok(Some(t)) => t,
                    Ok(None) => {
                        return RealStepResult::Output(Err(format!(
                            "Authorized MCP tool '{mcp_name}' not found"
                        )));
                    }
                    Err(_) => {
                        return RealStepResult::Output(
                            Err("Failed to resolve MCP tool".to_owned()),
                        );
                    }
                };
            let input_text = default_text.clone();
            let args = match mapped {
                Some(value) if value.is_object() => value,
                Some(_) => {
                    return RealStepResult::Output(Err(
                        "MCP step inputMapping must produce a JSON object".to_owned(),
                    ));
                }
                None => json!({ "input": input_text }),
            };
            match dispatch_mcp_tool_pipeline_step(
                state,
                principal,
                &tool,
                &args,
                origin_call_id,
                *force_approval,
            )
            .await
            {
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
                } => {
                    let invocation_id = approval_request
                        .get("invocationId")
                        .and_then(Value::as_str)
                        .and_then(|raw| Uuid::parse_str(raw).ok())
                        .filter(|id| !id.is_nil());
                    RealStepResult::AwaitingMcpApproval {
                        invocation_id,
                        approval_request,
                    }
                }
            }
        }
        _ => RealStepResult::Output(Err("Pipeline tool is unavailable".to_owned())),
    }
}

/// Rejects a definition that cannot be executed before any durable row is written.
pub(super) fn validate(defs: &[PipelineStepDef]) -> Result<(), ApiError> {
    agents_pipeline::PipelineEngine::validate_definitions(defs).map_err(|_| internal())
}
