//! Single-boundary live MCP tool dispatch: resolution, the consent gate, and tool telemetry.
//!
//! All outbound JSON-RPC calls execute strictly OUTSIDE Postgres `TenantTx` (see
//! [`super::mcp_execute::execute_prepared_call`]) and route through `agents-mcp::McpHttpClient`
//! (with connection-time `agents-egress` DNS pinning).
//!
//! Consent is bound to the exact call it approved: `(origin_kind, origin_call_id, server_id,
//! tool_id, approved schema hash, canonical argument hash, security revision)`. A consent can be
//! spent once, by one caller, for one revision. Anything else asks again.

use std::collections::{BTreeMap, HashMap};

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, UserId};
use agents_mcp::{ApprovalBinding, canonical_json, sha256_hex, verify_approval_binding};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::mcp_execute::{PreparedCallOutcome, execute_prepared_call, prepare_arguments};
use crate::AppState;
use crate::routes_kb_mcp::agent_binding::{
    AgentBinding, AgentBindings, ProfileVerdict, check_agent_binding, profile_verdict,
};
use crate::routes_kb_mcp::mcp_invocations::{
    InvocationBinding, PIPELINE_ORIGIN, PendingInvocation, consume_approved_invocation,
    ensure_pending_invocation, finish_invocation, redact_args_preview, seal_pending_args,
};
use crate::routes_kb_mcp::mcp_policy::{
    AgentToolPolicyOverride, McpPolicyRefusal, evaluate_dispatch_policy, load_live_tool_state,
};
use crate::routes_kb_mcp::mcp_skills::load_server_skills;
use crate::routes_kb_mcp::visible_resource_ids;
use crate::routes_prisms_billing::agent_mcp_profiles::AgentMcpToolOverrideDto;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::common::internal;

/// Bounds what one turn reads from the database. The model is sent far fewer, see
/// [`super::tool_search`].
const MAX_TURN_TOOLS: i64 = 512;

/// One authorized external MCP tool resolved for a chat turn or agent test run.
/// Runtime policy, pin, and endpoint fields are always re-read fresh inside `dispatch_mcp_tool`.
#[derive(Debug, Clone)]
pub(crate) struct AuthorizedMcpTool {
    pub tool_id: Uuid,
    pub server_id: Uuid,
    pub server_name: String,
    /// Model-facing function name (unique across the turn's tool list).
    pub alias_name: String,
    /// Exact tool name registered on the upstream MCP server.
    pub tool_name: String,
    pub description: String,
    pub input_schema: Value,
    /// The agent profile's HITL choice for this tool in this turn, when the tool was resolved
    /// through an agent MCP profile. `None` means "use the server/tool policy".
    pub policy_override: Option<AgentToolPolicyOverride>,
    /// The agent this call is for, as its server stood when the turn began; `None` without one.
    pub agent: Option<AgentBinding>,
}

impl AuthorizedMcpTool {
    #[must_use]
    pub fn to_openai_tool(&self) -> Value {
        let params = if self.input_schema.is_object() && self.input_schema.get("type").is_some() {
            self.input_schema.clone()
        } else {
            json!({ "type": "object", "properties": {} })
        };
        json!({
            "type": "function",
            "function": {
                "name": self.alias_name,
                "description": if self.description.trim().is_empty() {
                    format!("MCP tool {} on {}", self.tool_name, self.server_name)
                } else {
                    self.description.clone()
                },
                "parameters": params,
            }
        })
    }
}

/// One authorized workspace pipeline bound to an agent, exposed as a callable tool.
#[derive(Debug, Clone)]
pub(crate) struct AuthorizedBoundPipeline {
    pub pipeline_id: Uuid,
    pub alias_name: String,
    pub name: String,
    pub description: String,
}

impl AuthorizedBoundPipeline {
    #[must_use]
    pub fn to_openai_tool(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": self.alias_name,
                "description": if self.description.trim().is_empty() {
                    format!("Execute bound workspace pipeline: {}", self.name)
                } else {
                    format!("Execute bound pipeline '{}': {}", self.name, self.description)
                },
                "parameters": {
                    "type": "object",
                    "properties": {
                        "input": { "type": "string", "description": "Optional input query or text for pipeline steps" }
                    }
                }
            }
        })
    }
}

pub(crate) enum McpDispatchOutcome {
    Executed {
        ok: bool,
        summary: String,
        payload: Value,
    },
    ApprovalRequired {
        invocation_id: Uuid,
        summary: String,
        approval_request: Value,
        payload: Value,
    },
}

fn sanitize_alias_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == ' ' || ch == '.' {
            out.push('_');
        }
        if out.len() >= 48 {
            break;
        }
    }
    if out.is_empty() {
        "tool".to_owned()
    } else {
        out
    }
}

/// Reserves a model-facing alias that is unique within this turn.
///
/// The `mcp_{server}_{base}` fallback can itself collide (two servers with a similar short id, or
/// a tool literally named that), so the suffix loop ends with a tool-id prefix that cannot.
fn unique_alias(base: &str, server_id: Uuid, tool_id: Uuid, used: &mut Vec<String>) -> String {
    let taken = |used: &Vec<String>, candidate: &str| used.iter().any(|item| item == candidate);
    let reserved = super::kb_tools::is_kb_tool(base)
        || base == super::tool_search::FIND_TOOLS
        || base.starts_with("pipeline_");
    if !taken(used, base) && !reserved {
        used.push(base.to_owned());
        return base.to_owned();
    }
    let short: String = server_id.simple().to_string().chars().take(6).collect();
    let prefixed = format!("mcp_{short}_{base}");
    if !taken(used, &prefixed) {
        used.push(prefixed.clone());
        return prefixed;
    }
    for suffix in 2..64u32 {
        let candidate = format!("{prefixed}_{suffix}");
        if !taken(used, &candidate) {
            used.push(candidate.clone());
            return candidate;
        }
    }
    let id_prefix: String = tool_id.simple().to_string().chars().take(8).collect();
    let candidate = format!("mcp_{id_prefix}_{base}");
    used.push(candidate.clone());
    candidate
}

/// Resolves authorized, enabled MCP tools (with persisted schemas & pins) for a turn.
pub(crate) async fn load_authorized_mcp_tools(
    tx: &mut TenantTx<'_>,
    user: UserId,
    tool_ids: &[Uuid],
) -> Result<Vec<AuthorizedMcpTool>, ApiError> {
    if tool_ids.is_empty() {
        return Ok(Vec::new());
    }
    let visible_servers =
        crate::routes_kb_mcp::mcp_grants::visible_mcp_server_ids(tx, user).await?;
    if visible_servers.is_empty() {
        return Ok(Vec::new());
    }
    type Row = (Uuid, Uuid, String, String, String, Value);
    // Personal activation is a narrowing applied here, at the single resolution boundary: a member
    // who switched a server or tool off never sees it in a chat turn, and nobody else is affected.
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.id, s.id, s.name, t.tool_name, t.description, t.input_schema \
         FROM mcp_tools t \
         JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
         LEFT JOIN user_mcp_preferences p \
           ON p.tenant_id = t.tenant_id AND p.user_id = $3 AND p.server_id = s.id \
         WHERE t.id = ANY($1) AND s.id = ANY($2) AND s.is_enabled = true \
           AND t.approval_policy <> 'disabled' \
           AND (p.is_enabled IS NULL OR p.is_enabled) \
           AND (p.disabled_tool_ids IS NULL OR NOT (t.id = ANY(p.disabled_tool_ids))) \
         ORDER BY t.tool_name, t.id LIMIT $4",
    )
    .bind(tool_ids)
    .bind(&visible_servers)
    .bind(user.as_uuid())
    .bind(MAX_TURN_TOOLS)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if i64::try_from(rows.len()).unwrap_or(i64::MAX) >= MAX_TURN_TOOLS {
        tracing::warn!(
            tools = tool_ids.len(),
            "a turn has more tools than it can take"
        );
    }

    let mut used_aliases: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(rows.len());
    for (tool_id, server_id, server_name, tool_name, description, input_schema) in rows {
        let base = sanitize_alias_segment(&tool_name);
        let alias_name = unique_alias(&base, server_id, tool_id, &mut used_aliases);
        out.push(AuthorizedMcpTool {
            tool_id,
            server_id,
            server_name,
            alias_name,
            tool_name,
            description,
            input_schema,
            policy_override: None,
            agent: None,
        });
    }
    Ok(out)
}

/// Everything a chat turn needs from MCP: the callable tools and the integrations' prompt guidance.
#[derive(Debug, Default)]
pub(crate) struct McpRuntimeTools {
    pub tools: Vec<AuthorizedMcpTool>,
    pub skills: Vec<(String, String)>,
}

#[derive(Debug, sqlx::FromRow)]
struct ProfileBindingRow {
    server_id: Uuid,
    server_name: String,
    is_enabled: bool,
    skill_md: String,
    hitl_policy: String,
    tool_overrides_json: Jsonb<BTreeMap<Uuid, AgentMcpToolOverrideDto>>,
}

impl ProfileBindingRow {
    fn verdict(&self, tool_id: Uuid) -> ProfileVerdict {
        profile_verdict(
            self.is_enabled,
            &self.hitl_policy,
            &self.tool_overrides_json.0,
            tool_id,
        )
    }
}

/// Resolves the MCP tools and `skill.md` guidance for one turn.
///
/// For an agent, `agent_mcp_profiles` is authoritative for every server it covers: its enabled
/// flag, HITL posture and per-tool overrides decide what the model sees, and its `skill_md` (a copy
/// of the server guidance that the author may have rewritten) is what the prompt gets. Legacy
/// `tool_ids` keep working for every server without a profile row, so an agent saved before profiles
/// existed behaves exactly as before.
pub(crate) async fn load_mcp_runtime(
    tx: &mut TenantTx<'_>,
    user: UserId,
    bindings: &AgentBindings,
    legacy_tool_ids: &[Uuid],
) -> Result<McpRuntimeTools, ApiError> {
    let agent_id = bindings.agent_id;
    let profiles: Vec<ProfileBindingRow> = sqlx::query_as(
        "SELECT p.server_id, s.name AS server_name, p.is_enabled, p.skill_md, p.hitl_policy, \
                p.tool_overrides_json \
         FROM agent_mcp_profiles p \
         JOIN mcp_servers s ON s.tenant_id = p.tenant_id AND s.id = p.server_id \
         WHERE p.agent_id = $1 ORDER BY s.name ASC, p.server_id ASC",
    )
    .bind(agent_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;

    let mut candidate_ids: Vec<Uuid> = Vec::new();
    if !legacy_tool_ids.is_empty() {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT t.id FROM mcp_tools t WHERE t.id = ANY($1) \
             AND NOT EXISTS (SELECT 1 FROM agent_mcp_profiles p \
                             WHERE p.agent_id = $2 AND p.server_id = t.server_id)",
        )
        .bind(legacy_tool_ids)
        .bind(agent_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        candidate_ids.extend(ids);
    }
    let profile_by_server: HashMap<Uuid, &ProfileBindingRow> = profiles
        .iter()
        .map(|profile| (profile.server_id, profile))
        .collect();
    let profile_server_ids: Vec<Uuid> = profiles
        .iter()
        .filter(|profile| profile.is_enabled)
        .map(|profile| profile.server_id)
        .collect();
    if !profile_server_ids.is_empty() {
        let ids: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT t.id, t.server_id FROM mcp_tools t \
             JOIN agent_mcp_profiles p \
               ON p.tenant_id = t.tenant_id AND p.server_id = t.server_id AND p.agent_id = $2 \
             WHERE t.server_id = ANY($1) AND t.approval_policy <> 'disabled' \
               AND p.is_enabled AND p.hitl_policy <> 'disabled'",
        )
        .bind(&profile_server_ids)
        .bind(agent_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        candidate_ids.extend(
            ids.into_iter()
                .filter(|(tool, server)| {
                    profile_by_server
                        .get(server)
                        .is_some_and(|profile| profile.verdict(*tool) != ProfileVerdict::Off)
                })
                .map(|(tool, _)| tool),
        );
    }
    candidate_ids.sort_unstable();
    candidate_ids.dedup();

    let mut tools = load_authorized_mcp_tools(tx, user, &candidate_ids).await?;
    let mut kept: Vec<AuthorizedMcpTool> = Vec::with_capacity(tools.len());
    for mut tool in tools.drain(..) {
        if let Some(profile) = profile_by_server.get(&tool.server_id) {
            // Fail closed even though the candidate query already filtered these: an override read
            // from JSON must never be the only thing standing between a tool and the model.
            match profile.verdict(tool.tool_id) {
                ProfileVerdict::Off => continue,
                ProfileVerdict::On(choice) => tool.policy_override = choice,
            }
        }
        tool.agent = bindings.of(tool.server_id);
        kept.push(tool);
    }

    // Guidance follows the tools the model can actually call: a skill for a tool that is not in
    // this turn is prompt noise, and for an agent it is the profile's own copy.
    let skills = if agent_id.is_some() {
        profiles
            .iter()
            .filter(|profile| {
                profile.is_enabled
                    && !profile.skill_md.trim().is_empty()
                    && kept.iter().any(|tool| tool.server_id == profile.server_id)
            })
            .map(|profile| (profile.server_name.clone(), profile.skill_md.clone()))
            .collect()
    } else {
        let mut server_ids: Vec<Uuid> = kept.iter().map(|tool| tool.server_id).collect();
        server_ids.sort_unstable();
        server_ids.dedup();
        load_server_skills(tx, &server_ids).await?
    };

    Ok(McpRuntimeTools {
        tools: kept,
        skills,
    })
}

/// Loads authorized pipelines bound to an agent so they can be invoked as tools.
pub(crate) async fn load_authorized_bound_pipelines(
    tx: &mut TenantTx<'_>,
    user: UserId,
    pipeline_ids: &[Uuid],
) -> Result<Vec<AuthorizedBoundPipeline>, ApiError> {
    if pipeline_ids.is_empty() {
        return Ok(Vec::new());
    }
    let visible = visible_resource_ids(tx, user, "pipelines", "pipeline", pipeline_ids).await?;
    if visible.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, description FROM pipelines \
         WHERE id = ANY($1) AND deleted_at IS NULL ORDER BY id DESC LIMIT 12",
    )
    .bind(&visible)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows
        .into_iter()
        .enumerate()
        .map(|(idx, (pipeline_id, name, description))| {
            let slug = sanitize_alias_segment(&name);
            let alias_name = format!("pipeline_{}_{}", idx + 1, slug);
            AuthorizedBoundPipeline {
                pipeline_id,
                alias_name,
                name,
                description,
            }
        })
        .collect())
}

fn dispatch_error(error: &str, summary: String) -> McpDispatchOutcome {
    McpDispatchOutcome::Executed {
        ok: false,
        summary,
        payload: json!({ "error": error }),
    }
}

fn refusal_outcome(refusal: McpPolicyRefusal) -> McpDispatchOutcome {
    McpDispatchOutcome::Executed {
        ok: false,
        summary: refusal.message,
        payload: json!({ "error": refusal.code }),
    }
}

fn internal_error() -> McpDispatchOutcome {
    dispatch_error(
        "mcp_authz_internal",
        "Database error verifying MCP authorization".to_owned(),
    )
}

fn executed(outcome: PreparedCallOutcome) -> McpDispatchOutcome {
    McpDispatchOutcome::Executed {
        ok: outcome.ok,
        summary: outcome.summary,
        payload: outcome.payload,
    }
}

/// Executes a live MCP tool through the unified authorization, schema-pinning, single-use
/// approval, and connection-time egress boundary.
pub(crate) async fn dispatch_mcp_tool(
    state: &AppState,
    principal: &Principal,
    tool: &AuthorizedMcpTool,
    raw_args: &Value,
) -> McpDispatchOutcome {
    let origin_call_id = Uuid::now_v7().to_string();
    dispatch_mcp_tool_for_origin(
        state,
        principal,
        tool,
        raw_args,
        "chat",
        &origin_call_id,
        false,
    )
    .await
}

/// Pipeline step dispatch: the origin key is `{run_id}:{step_index}`, so a resume re-issues the
/// exact same event and `consume_approved_invocation` can atomically spend the recorded consent.
///
/// `force_approval` carries the pipeline step's own `requiresApproval` into the composition below,
/// so a pipeline author cannot be silently overruled by a tool whose policy is `automatic`.
pub(crate) async fn dispatch_mcp_tool_pipeline_step(
    state: &AppState,
    principal: &Principal,
    tool: &AuthorizedMcpTool,
    raw_args: &Value,
    origin_call_id: &str,
    force_approval: bool,
) -> McpDispatchOutcome {
    dispatch_mcp_tool_for_origin(
        state,
        principal,
        tool,
        raw_args,
        PIPELINE_ORIGIN,
        origin_call_id,
        force_approval,
    )
    .await
}

/// Origin-explicit dispatch used by pipelines (`pipeline`), the playground (`playground`), and
/// agent tests (`agent_test`). The origin key makes durable consent idempotent per event.
pub(crate) async fn dispatch_mcp_tool_for_origin(
    state: &AppState,
    principal: &Principal,
    tool: &AuthorizedMcpTool,
    raw_args: &Value,
    origin_kind: &str,
    origin_call_id: &str,
    force_approval: bool,
) -> McpDispatchOutcome {
    // 1. Short TenantTx: re-verify actor authorization & live DB state (fail closed on revocation).
    let (live, choice) = {
        let mut tx = match tenant_tx(state, principal).await {
            Ok(tx) => tx,
            Err(_) => return internal_error(),
        };
        let loaded =
            load_live_tool_state(&mut tx, principal.user_id, tool.server_id, tool.tool_id).await;
        // The agent may have lost the server, or tightened its approvals, since the turn began.
        let choice = match tool.agent {
            Some(agent) => check_agent_binding(&mut tx, agent, tool.server_id, tool.tool_id).await,
            None => Ok(Ok(tool.policy_override)),
        };
        let committed = tx.commit().await;
        match (loaded, choice, committed) {
            (Ok(Some(live)), Ok(choice), Ok(())) => (live, choice),
            (Ok(None), ..) => {
                return dispatch_error(
                    "mcp_tool_not_found",
                    "MCP tool no longer exists".to_owned(),
                );
            }
            _ => return internal_error(),
        }
    };

    // 2. The unified policy ladder: enabled server, disabled catalog entry, origin allowlist,
    //    per-tool disablement, delegation, drift.
    if let Some(refusal) = evaluate_dispatch_policy(&live) {
        return refusal_outcome(refusal);
    }
    let policy_override = match choice {
        Ok(choice) => choice,
        Err(refusal) => return refusal_outcome(refusal),
    };

    // 3. Schema pin, pinned parameters, and real JSON Schema validation.
    let prepared_args = match prepare_arguments(&live, raw_args) {
        Ok(value) => value,
        Err(err) => {
            return McpDispatchOutcome::Executed {
                ok: false,
                summary: format!("MCP guard rejected call: {err}"),
                payload: json!({ "error": "mcp_guard_rejected", "detail": err.to_string() }),
            };
        }
    };

    let pipeline_step = (origin_kind == PIPELINE_ORIGIN).then_some(origin_call_id);

    // 4. Consent gate.
    let jcs_hash = sha256_hex(&canonical_json(&prepared_args));
    if live.requires_approval_with(force_approval, policy_override) {
        let consumed = match consume_durable_consent(
            state,
            principal,
            InvocationBinding {
                invocation_id: None,
                origin_kind,
                origin_call_id,
                server_id: tool.server_id,
                tool_id: tool.tool_id,
                tool_name: &tool.tool_name,
                approved_schema_sha256: &live.approved_schema_sha256,
                jcs_args_hash: &jcs_hash,
                security_revision: live.security_revision,
            },
        )
        .await
        {
            Ok(id) => id,
            Err(_) => return internal_error(),
        };
        let consumed = match consumed {
            Some(id) => Some(id),
            None => {
                // Legacy single-use approval: only reachable when NO durable invocation row exists
                // for this origin event, i.e. a chat turn that started before this release.
                match legacy_consent_available(state, principal, origin_kind, origin_call_id).await
                {
                    Ok(false) => None,
                    Ok(true) => consume_matching_approval(
                        state,
                        principal,
                        tool.server_id,
                        &tool.tool_name,
                        &live.approved_schema_sha256,
                        &jcs_hash,
                        live.security_revision,
                    )
                    .await
                    .then_some(Uuid::nil()),
                    Err(_) => return internal_error(),
                }
            }
        };
        if let Some(invocation_id) = consumed {
            let outcome = execute_prepared_call(
                state,
                principal,
                &live,
                prepared_args,
                tool.agent,
                true,
                pipeline_step,
            )
            .await;
            finish_invocation(
                state,
                principal,
                invocation_id,
                outcome.ok,
                &outcome.summary,
                &outcome.payload,
            )
            .await;
            return executed(outcome);
        }
        let pending = match request_pending_consent(
            state,
            principal,
            tool,
            &live,
            origin_kind,
            origin_call_id,
            &jcs_hash,
            &prepared_args,
        )
        .await
        {
            Ok(pending) => pending,
            Err(_) => return internal_error(),
        };
        let (invocation_id, security_revision) = pending;
        // The client only ever receives a redacted preview: the exact effective arguments stay
        // sealed server-side until an approved execution unseals them.
        let approval_request = json!({
            "serverId": tool.server_id,
            "serverName": tool.server_name,
            "toolName": tool.tool_name,
            "toolSchemaSha256": live.approved_schema_sha256,
            "resourceVersion": 1,
            "securityRevision": security_revision,
            "invocationId": invocation_id,
            "argsPreview": redact_args_preview(&prepared_args),
            "capabilityClassification": live.capability_classification,
        });
        return McpDispatchOutcome::ApprovalRequired {
            invocation_id,
            summary: format!("Approval required for {}", tool.tool_name),
            payload: approval_payload_for_model(&approval_request),
            approval_request,
        };
    }

    executed(
        execute_prepared_call(
            state,
            principal,
            &live,
            prepared_args,
            tool.agent,
            false,
            pipeline_step,
        )
        .await,
    )
}

/// What the model reads while a call waits for approval. The arguments preview is for the person who
/// approves: it hides credentials only, and the next model call may go to another provider.
fn approval_payload_for_model(approval_request: &Value) -> Value {
    let mut request = approval_request.clone();
    if let Some(fields) = request.as_object_mut() {
        fields.remove("argsPreview");
    }
    json!({
        "status": "approval_required",
        "approvalRequest": request,
        "instruction": "Pause and tell the user that this tool action requires their one-click approval before running."
    })
}

async fn consume_durable_consent(
    state: &AppState,
    principal: &Principal,
    binding: InvocationBinding<'_>,
) -> Result<Option<Uuid>, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let consumed = consume_approved_invocation(&mut tx, principal.user_id, &binding).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(consumed)
}

/// True when a durable invocation row exists for this origin event.
async fn legacy_consent_available(
    state: &AppState,
    principal: &Principal,
    origin_kind: &str,
    origin_call_id: &str,
) -> Result<bool, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM mcp_invocations \
         WHERE tenant_id = $1 AND actor_user_id = $2 AND origin_kind = $3 AND origin_call_id = $4)",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(origin_kind)
    .bind(origin_call_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(!exists)
}

#[allow(clippy::too_many_arguments, reason = "one consent request context")]
async fn request_pending_consent(
    state: &AppState,
    principal: &Principal,
    tool: &AuthorizedMcpTool,
    live: &crate::routes_kb_mcp::mcp_policy::McpToolLiveState,
    origin_kind: &str,
    origin_call_id: &str,
    jcs_hash: &str,
    prepared_args: &Value,
) -> Result<(Uuid, i64), ApiError> {
    let invocation_id = Uuid::now_v7();
    let sealed = seal_pending_args(state, principal.tenant_id, invocation_id, prepared_args)?;
    let mut tx = tenant_tx(state, principal).await?;
    let result = ensure_pending_invocation(
        &mut tx,
        principal.user_id,
        PendingInvocation {
            invocation_id,
            server_id: tool.server_id,
            tool_id: tool.tool_id,
            tool_name: &tool.tool_name,
            origin_kind,
            origin_call_id,
            security_revision: live.security_revision,
            approved_schema_sha256: &live.approved_schema_sha256,
            jcs_args_hash: jcs_hash,
            args_preview: redact_args_preview(prepared_args),
            args_sealed_envelope: Some(sealed),
            agent: tool.agent,
        },
    )
    .await;
    let committed = tx.commit().await;
    match (result, committed) {
        (Ok(pending), Ok(())) => Ok((pending.id, pending.security_revision)),
        _ => Err(internal()),
    }
}

/// Legacy single-use `mcp_approvals` consumption, kept only for a chat turn that started before
/// durable invocations existed. It verifies the LIVE security revision instead of trusting the
/// stored one, so a consent approved against an older revision can never be spent now.
#[allow(clippy::too_many_arguments, reason = "one approval binding")]
async fn consume_matching_approval(
    state: &AppState,
    principal: &Principal,
    server_id: Uuid,
    tool_name: &str,
    schema_sha256: &str,
    jcs_args_hash: &str,
    live_security_revision: i64,
) -> bool {
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return false;
    };
    type ApprovalRow = (Uuid, i32, String, String, chrono::DateTime<Utc>);
    let candidate: Option<ApprovalRow> = sqlx::query_as(
        "SELECT id, resource_version, tool_schema_sha256, jcs_args_hash, expires_at \
         FROM mcp_approvals \
         WHERE actor_user_id = $1 AND server_id = $2 AND tool_name = $3 \
           AND tool_schema_sha256 = $4 AND jcs_args_hash = $5 \
           AND consumed_at IS NULL AND expires_at > now() \
         ORDER BY created_at DESC LIMIT 1 FOR UPDATE",
    )
    .bind(principal.user_id.as_uuid())
    .bind(server_id)
    .bind(tool_name)
    .bind(schema_sha256)
    .bind(jcs_args_hash)
    .fetch_optional(tx.conn())
    .await
    .ok()
    .flatten();

    let Some((approval_id, res_ver, stored_schema, stored_args, expires_at)) = candidate else {
        let _ = tx.commit().await;
        return false;
    };
    let Ok(resource_version) = u32::try_from(res_ver) else {
        let _ = tx.commit().await;
        return false;
    };
    if i64::from(resource_version) != live_security_revision {
        // The server moved on since this approval was minted: require a fresh decision.
        let _ = tx.commit().await;
        return false;
    }
    let expected = ApprovalBinding {
        approval_id,
        tenant_id: principal.tenant_id,
        actor_id: principal.user_id,
        server_id,
        tool_name: tool_name.to_owned(),
        resource_version,
        tool_schema_sha256: stored_schema,
        jcs_args_hash: stored_args,
        expires_at_unix: expires_at.timestamp(),
    };
    let actual = ApprovalBinding {
        approval_id,
        tenant_id: principal.tenant_id,
        actor_id: principal.user_id,
        server_id,
        tool_name: tool_name.to_owned(),
        resource_version,
        tool_schema_sha256: schema_sha256.to_owned(),
        jcs_args_hash: jcs_args_hash.to_owned(),
        expires_at_unix: expires_at.timestamp(),
    };
    if verify_approval_binding(&expected, &actual, Utc::now().timestamp()).is_err() {
        let _ = tx.commit().await;
        return false;
    }
    let updated = sqlx::query(
        "UPDATE mcp_approvals SET consumed_at = now() \
         WHERE id = $1 AND consumed_at IS NULL",
    )
    .bind(approval_id)
    .execute(tx.conn())
    .await;
    if updated.is_ok_and(|r| r.rows_affected() == 1) {
        tx.commit().await.is_ok()
    } else {
        false
    }
}

/// Records one privacy-preserving tool invocation event (zero prompt/arg content).
#[allow(
    clippy::too_many_arguments,
    reason = "maps 1:1 to agent_tool_events columns"
)]
pub(crate) async fn record_tool_event(
    state: &AppState,
    principal: &Principal,
    agent_id: Option<Uuid>,
    agent_version_id: Option<Uuid>,
    run_id: Uuid,
    tool_kind: &str,
    tool_name: &str,
    ok: bool,
    approval_required: bool,
    elapsed_ms: u64,
) {
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return;
    };
    let _ = sqlx::query(
        "INSERT INTO agent_tool_events \
         (id, tenant_id, agent_id, agent_version_id, run_id, tool_kind, tool_name, \
          ok, approval_required, elapsed_ms) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(Uuid::now_v7())
    .bind(principal.tenant_id.as_uuid())
    .bind(agent_id)
    .bind(agent_version_id)
    .bind(run_id)
    .bind(tool_kind)
    .bind(tool_name)
    .bind(ok)
    .bind(approval_required)
    .bind(i64::try_from(elapsed_ms).unwrap_or(0))
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

/// Hashes one prepared argument object the same way the consent store does.
#[must_use]
pub(crate) fn argument_hash(prepared_args: &Value) -> String {
    sha256_hex(&canonical_json(prepared_args))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_model_never_reads_the_arguments_waiting_for_approval() {
        let request = json!({
            "toolName": "send_mail",
            "invocationId": "i1",
            "argsPreview": {"body": "NIK 3171011708450001"},
        });
        let payload = approval_payload_for_model(&request);
        assert!(
            !payload.to_string().contains("3171011708450001"),
            "{payload}"
        );
        assert_eq!(
            payload.pointer("/approvalRequest/toolName"),
            Some(&json!("send_mail"))
        );
        assert_eq!(payload.get("status"), Some(&json!("approval_required")));
    }

    #[test]
    fn alias_fallback_is_unique_even_when_it_collides() {
        let server = Uuid::now_v7();
        let tool = Uuid::now_v7();
        let mut used = vec!["lookup".to_owned()];
        let first = unique_alias("lookup", server, tool, &mut used);
        assert!(first.starts_with("mcp_"), "{first}");
        let second = unique_alias("lookup", server, tool, &mut used);
        assert_ne!(first, second);
        assert!(second.ends_with("_2"), "{second}");
        let third = unique_alias("lookup", server, tool, &mut used);
        assert!(third.ends_with("_3"), "{third}");
        assert_eq!(used.len(), 4);
    }

    #[test]
    fn alias_base_is_sanitized_and_bounded() {
        assert_eq!(sanitize_alias_segment("List Issues!"), "list_issues");
        assert_eq!(sanitize_alias_segment(""), "tool");
        assert!(sanitize_alias_segment(&"a".repeat(200)).len() <= 48);
    }

    #[test]
    fn kb_and_pipeline_names_never_take_the_bare_alias() {
        let mut used = Vec::new();
        let alias = unique_alias("kb_search", Uuid::now_v7(), Uuid::now_v7(), &mut used);
        assert!(alias.starts_with("mcp_"), "{alias}");
    }
}
