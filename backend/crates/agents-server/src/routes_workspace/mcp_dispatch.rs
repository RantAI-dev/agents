//! Single-boundary live MCP tool dispatch, schema pinning, single-use approval verification,
//! and privacy-preserving tool telemetry (`agent_tool_events`).
//!
//! All outbound JSON-RPC calls execute strictly OUTSIDE Postgres `TenantTx` and route through
//! `agents-mcp::McpHttpClient` (with connection-time `agents-egress` DNS pinning).

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::OrgUnitStore;
use agents_kernel::{ApiError, UserId};
use agents_mcp::{
    ApprovalBinding, McpHttpClient, ToolSchemaPin, canonical_json, compute_schema_hash,
    prepare_tool_arguments, sha256_hex, verify_approval_binding,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::routes_kb_mcp::mcp_connections::resolve_mcp_credentials;
use crate::routes_kb_mcp::mcp_grants::{
    endpoint_allowed_by_policy, evaluate_mcp_access, load_mcp_policy, visible_mcp_server_ids,
};
use crate::routes_kb_mcp::mcp_invocations::{
    PendingInvocation, consume_approved_invocation, ensure_pending_invocation, redact_args_preview,
};
use crate::routes_kb_mcp::visible_resource_ids;
use crate::routes_prisms_billing::shared::tenant_tx;
use crate::routes_workspace::common::internal;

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

/// Resolves authorized, enabled MCP tools (with persisted schemas & pins) for a turn.
pub(crate) async fn load_authorized_mcp_tools(
    tx: &mut TenantTx<'_>,
    user: UserId,
    tool_ids: &[Uuid],
) -> Result<Vec<AuthorizedMcpTool>, ApiError> {
    if tool_ids.is_empty() {
        return Ok(Vec::new());
    }
    let visible_servers = visible_mcp_server_ids(tx, user).await?;
    if visible_servers.is_empty() {
        return Ok(Vec::new());
    }
    type Row = (Uuid, Uuid, String, String, String, Value);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.id, s.id, s.name, t.tool_name, t.description, t.input_schema \
         FROM mcp_tools t \
         JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
         WHERE t.id = ANY($1) AND s.id = ANY($2) AND s.is_enabled = true \
           AND t.approval_policy <> 'disabled' \
         ORDER BY t.tool_name, t.id LIMIT 24",
    )
    .bind(tool_ids)
    .bind(&visible_servers)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;

    let mut used_aliases: Vec<String> = Vec::new();
    let mut out = Vec::with_capacity(rows.len());
    for (tool_id, server_id, server_name, tool_name, description, input_schema) in rows {
        let base = sanitize_alias_segment(&tool_name);
        let alias_name = if !used_aliases.contains(&base)
            && !super::kb_tools::is_kb_tool(&base)
            && !base.starts_with("pipeline_")
        {
            base
        } else {
            let short: String = server_id.simple().to_string().chars().take(6).collect();
            format!("mcp_{short}_{base}")
        };
        used_aliases.push(alias_name.clone());
        out.push(AuthorizedMcpTool {
            tool_id,
            server_id,
            server_name,
            alias_name,
            tool_name,
            description,
            input_schema,
        });
    }
    Ok(out)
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

fn allowed_properties_from_schema(schema: &Value) -> Vec<&str> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|obj| obj.keys().map(String::as_str).collect())
        .unwrap_or_default()
}

/// True for tool names that read as state-changing operations. The tenant policy floor
/// (`require_approval_for_writes`) escalates `automatic` to a one-click approval for these only,
/// so a read-only health check is not turned into a prompt. This is a naming heuristic by design:
/// MCP exposes no read/write annotation, so the tenant admin's policy is the actual control.
fn is_write_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    [
        "create", "update", "delete", "remove", "write", "send", "post", "put", "patch", "run",
        "execute", "invoke", "submit", "publish", "upload", "revoke", "grant", "set_",
    ]
    .iter()
    .any(|verb| lower.contains(verb))
}

fn dispatch_error(error: &str, summary: String) -> McpDispatchOutcome {
    McpDispatchOutcome::Executed {
        ok: false,
        summary,
        payload: json!({ "error": error }),
    }
}

struct LiveToolState {
    endpoint_url: String,
    credential_mode: String,
    approved_schema_sha256: String,
    observed_schema_sha256: String,
    catalog_state: String,
    pinned_params: Value,
    is_delegated_enabled: bool,
    approval_policy: String,
    security_revision: i64,
    allow_origins: Vec<String>,
    allow_shared_delegation: bool,
    require_approval_for_writes: bool,
    delegation_active: bool,
}

/// Marks one tool as drifted and disables delegation until an editor re-approves it.
async fn mark_catalog_drift(
    state: &AppState,
    principal: &Principal,
    server_id: Uuid,
    tool_id: Uuid,
    observed_hash: Option<&str>,
) {
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE mcp_tools SET catalog_state = 'drift', \
             observed_schema_sha256 = COALESCE($2, observed_schema_sha256), \
             is_delegated_enabled = false, updated_at = now() \
         WHERE tenant_id = $3 AND id = $1 AND server_id = $4",
    )
    .bind(tool_id)
    .bind(observed_hash)
    .bind(principal.tenant_id.as_uuid())
    .bind(server_id)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

async fn load_live_tool_state(
    state: &AppState,
    principal: &Principal,
    tool: &AuthorizedMcpTool,
) -> Result<LiveToolState, McpDispatchOutcome> {
    let mut tx = tenant_tx(state, principal).await.map_err(|_| {
        dispatch_error(
            "mcp_authz_internal",
            "Database error verifying MCP authorization".to_owned(),
        )
    })?;
    match evaluate_mcp_access(&mut tx, principal.user_id, tool.server_id).await {
        Ok(Some(access)) if access.can_view => {}
        Ok(_) => {
            return Err(dispatch_error(
                "mcp_access_revoked",
                "Access to MCP server was revoked".to_owned(),
            ));
        }
        Err(_) => {
            return Err(dispatch_error(
                "mcp_authz_internal",
                "Database error verifying MCP authorization".to_owned(),
            ));
        }
    }
    type LiveRow = (
        bool,
        String,
        String,
        String,
        String,
        String,
        Value,
        Value,
        bool,
        String,
        i64,
        Option<Uuid>,
    );
    let row: Option<LiveRow> = sqlx::query_as(
        "SELECT s.is_enabled, s.endpoint_url, s.credential_mode, t.approved_schema_sha256, \
                t.observed_schema_sha256, t.catalog_state, t.input_schema, t.pinned_params, \
                t.is_delegated_enabled, t.approval_policy, s.security_revision, s.owner_user_id \
         FROM mcp_tools t \
         JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
         WHERE t.id = $1 AND s.id = $2",
    )
    .bind(tool.tool_id)
    .bind(tool.server_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| {
        dispatch_error(
            "mcp_authz_internal",
            "Database error loading MCP tool".to_owned(),
        )
    })?;
    let Some(row) = row else {
        return Err(dispatch_error(
            "mcp_tool_not_found",
            "MCP tool no longer exists".to_owned(),
        ));
    };
    let policy = load_mcp_policy(&mut tx).await.unwrap_or_default();
    let is_owner = row.11 == Some(principal.user_id.as_uuid());
    let units = OrgUnitStore::user_org_unit_ancestors(&mut tx, principal.user_id)
        .await
        .unwrap_or_default();
    let delegation_active: bool = if !row.8 {
        false
    } else {
        let owner_id = row.11.unwrap_or(principal.user_id.as_uuid());
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM mcp_delegations d \
              WHERE d.tenant_id = $1 AND d.server_id = $2 \
                AND (d.tool_id IS NULL OR d.tool_id = $3) \
                AND d.owner_user_id = $4 AND d.revoked_at IS NULL \
                AND (d.expires_at IS NULL OR d.expires_at > now()) \
                AND (d.grantee_principal_kind = 'tenant' \
                     OR (d.grantee_principal_kind = 'user' AND d.grantee_principal_id = $5) \
                     OR (d.grantee_principal_kind = 'org_unit' \
                         AND d.grantee_principal_id = ANY($6))))",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(tool.server_id)
        .bind(tool.tool_id)
        .bind(owner_id)
        .bind(principal.user_id.as_uuid())
        .bind(&units)
        .fetch_one(tx.conn())
        .await
        .unwrap_or(false)
    };
    tx.commit().await.map_err(|_| {
        dispatch_error(
            "mcp_authz_internal",
            "Database error committing MCP state".to_owned(),
        )
    })?;
    Ok(LiveToolState {
        endpoint_url: row.1,
        credential_mode: row.2,
        approved_schema_sha256: row.3,
        observed_schema_sha256: row.4,
        catalog_state: row.5,
        pinned_params: row.7,
        is_delegated_enabled: row.8,
        approval_policy: row.9,
        security_revision: row.10,
        allow_origins: policy.allowed_origins,
        allow_shared_delegation: policy.allow_shared_delegation,
        require_approval_for_writes: policy.require_approval_for_writes,
        delegation_active: is_owner || delegation_active,
    })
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
        "pipeline",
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
    let live = match load_live_tool_state(state, principal, tool).await {
        Ok(live) => live,
        Err(outcome) => return outcome,
    };

    if !live.endpoint_url.is_empty()
        && !endpoint_allowed_by_policy(&live.endpoint_url, &live.allow_origins)
    {
        return dispatch_error(
            "mcp_origin_not_allowed",
            format!(
                "MCP server '{}' is not allowed by the tenant origin policy",
                tool.server_name
            ),
        );
    }
    if approval_policy_disabled(&live.approval_policy) {
        return dispatch_error(
            "mcp_tool_disabled",
            format!("MCP tool '{}' is disabled", tool.tool_name),
        );
    }
    if live.credential_mode == "shared_individual"
        && (!live.allow_shared_delegation || !live.is_delegated_enabled || !live.delegation_active)
    {
        return dispatch_error(
            "mcp_delegation_not_authorized",
            format!(
                "Shared individual credentials for '{}' are not delegated to you",
                tool.server_name
            ),
        );
    }
    // Catalog gate: a drifted or removed tool never executes, in any credential mode.
    if live.catalog_state != "active" || live.approved_schema_sha256 != live.observed_schema_sha256
    {
        return dispatch_error(
            "mcp_schema_drift_detected",
            format!(
                "Schema drift detected on {}; re-sync and re-approve required",
                tool.tool_name
            ),
        );
    }

    // 2. Resolve sealed credentials for exactly this caller/mode (never another member's token).
    let credential = match resolve_mcp_credentials(state, principal, tool.server_id).await {
        Ok(value) => value,
        Err(_) => {
            return dispatch_error(
                "mcp_credentials_unavailable",
                format!(
                    "MCP credentials for '{}' could not be resolved",
                    tool.server_name
                ),
            );
        }
    };
    if credential.auth_kind == "oauth2" && credential.status == "needs_reauth" {
        return dispatch_error(
            "mcp_reauthentication_required",
            format!(
                "MCP OAuth connection for '{}' must be re-authorized",
                tool.server_name
            ),
        );
    }

    // 3. Execute live calls strictly OUTSIDE TenantTx with egress pinning and sealed auth headers.
    let client = match McpHttpClient::connect(
        &live.endpoint_url,
        Some(credential.headers),
        state.allow_loopback_mcp_for_tests,
    )
    .await
    {
        Ok(client) => client,
        Err(err) => {
            return dispatch_error(
                "mcp_connect_failed",
                format!("MCP connection blocked: {err}"),
            );
        }
    };

    // 4. FAIL-CLOSED live discovery: an unreachable server, a vanished tool, or any schema hash
    //    change refuses execution and flips the catalog to `drift` until a human re-approves.
    let remote_tools = match client.list_tools().await {
        Ok(tools) => tools,
        Err(err) => {
            mark_catalog_drift(state, principal, tool.server_id, tool.tool_id, None).await;
            return dispatch_error(
                "mcp_discovery_failed",
                format!(
                    "Could not verify the live schema for '{}': {err}",
                    tool.tool_name
                ),
            );
        }
    };
    let Some(remote_tool) = remote_tools
        .iter()
        .find(|remote| remote.name == tool.tool_name)
    else {
        mark_catalog_drift(state, principal, tool.server_id, tool.tool_id, None).await;
        return dispatch_error(
            "mcp_schema_drift_detected",
            format!(
                "Tool '{}' is no longer exposed by the MCP server",
                tool.tool_name
            ),
        );
    };
    let live_schema = remote_tool
        .input_schema
        .clone()
        .unwrap_or_else(|| json!({}));
    let live_hash = compute_schema_hash(&live_schema);
    if live_hash != live.approved_schema_sha256 {
        mark_catalog_drift(
            state,
            principal,
            tool.server_id,
            tool.tool_id,
            Some(&live_hash),
        )
        .await;
        return dispatch_error(
            "mcp_schema_drift_detected",
            format!(
                "Schema drift detected on {}; re-sync and re-approve required",
                tool.tool_name
            ),
        );
    }

    // 5. Enforce schema-pin & server-pinned parameters (blocks override attempts & schema drift).
    let pinned_map: Map<String, Value> =
        live.pinned_params.as_object().cloned().unwrap_or_default();
    let additional_forbidden = live_schema
        .get("additionalProperties")
        .and_then(Value::as_bool)
        == Some(false);
    let pin = ToolSchemaPin {
        tool_name: tool.tool_name.clone(),
        schema_sha256: live.approved_schema_sha256.clone(),
        additional_properties_forbidden: additional_forbidden,
        pinned_params: pinned_map,
        // `personal` and `tenant_service` run under caller/service scope; `shared_individual`
        // strictly requires explicit delegation approval (checked above).
        is_delegated_enabled: true,
    };
    let allowed_props = allowed_properties_from_schema(&live_schema);
    let prepared_args = match prepare_tool_arguments(&pin, &live_schema, raw_args, &allowed_props) {
        Ok(value) => value,
        Err(err) => {
            return McpDispatchOutcome::Executed {
                ok: false,
                summary: format!("MCP guard rejected call: {err}"),
                payload: json!({ "error": "mcp_guard_rejected", "detail": err.to_string() }),
            };
        }
    };

    // 6. Approval gate: the pipeline step's own gate, the per-tool policy, and the tenant write
    //    floor all compose with OR, so none of them can be overruled by another being permissive.
    let write_floor = live.require_approval_for_writes
        && live.approval_policy == "automatic"
        && is_write_tool(&tool.tool_name);
    let requires_approval = force_approval || live.approval_policy == "ask" || write_floor;
    if requires_approval {
        let jcs_hash = sha256_hex(&canonical_json(&prepared_args));
        let durable = {
            match tenant_tx(state, principal).await {
                Ok(mut tx) => {
                    let approved = consume_approved_invocation(
                        &mut tx,
                        principal.user_id,
                        tool.server_id,
                        &tool.tool_name,
                        &live.approved_schema_sha256,
                        &jcs_hash,
                    )
                    .await
                    .unwrap_or(false);
                    let _ = tx.commit().await;
                    approved
                }
                Err(_) => false,
            }
        };
        let consumed = durable
            || consume_matching_approval(
                state,
                principal,
                tool.server_id,
                &tool.tool_name,
                &live.approved_schema_sha256,
                &jcs_hash,
            )
            .await;
        if !consumed {
            let preview = redact_args_preview(&prepared_args);
            let pending = match tenant_tx(state, principal).await {
                Ok(mut tx) => {
                    let result = ensure_pending_invocation(
                        &mut tx,
                        principal.user_id,
                        PendingInvocation {
                            server_id: tool.server_id,
                            tool_id: tool.tool_id,
                            tool_name: &tool.tool_name,
                            origin_kind,
                            origin_call_id,
                            security_revision: live.security_revision,
                            approved_schema_sha256: &live.approved_schema_sha256,
                            jcs_args_hash: &jcs_hash,
                            args_preview: preview.clone(),
                        },
                    )
                    .await;
                    let _ = tx.commit().await;
                    result.ok()
                }
                Err(_) => None,
            };
            let (invocation_id, security_revision) =
                pending.unwrap_or((Uuid::nil(), live.security_revision));
            let approval_request = json!({
                "serverId": tool.server_id,
                "serverName": tool.server_name,
                "toolName": tool.tool_name,
                "toolSchemaSha256": live.approved_schema_sha256,
                "resourceVersion": 1,
                "securityRevision": security_revision,
                "invocationId": invocation_id,
                "args": prepared_args,
            });
            return McpDispatchOutcome::ApprovalRequired {
                summary: format!("Approval required for {}", tool.tool_name),
                approval_request: approval_request.clone(),
                payload: json!({
                    "status": "approval_required",
                    "approvalRequest": approval_request,
                    "instruction": "Pause and tell the user that this tool action requires their one-click approval before running."
                }),
            };
        }
    }

    match client.call_tool(&tool.tool_name, prepared_args).await {
        Ok(out) => {
            let ok = !out.is_error;
            let summary = if ok {
                format!("{} completed", tool.tool_name)
            } else {
                format!("{} returned error", tool.tool_name)
            };
            McpDispatchOutcome::Executed {
                ok,
                summary,
                payload: json!({
                    "ok": ok,
                    "tool": tool.tool_name,
                    "content": out.content,
                }),
            }
        }
        Err(err) => dispatch_error("mcp_call_failed", format!("MCP call failed: {err}")),
    }
}

fn approval_policy_disabled(policy: &str) -> bool {
    policy == "disabled"
}

async fn consume_matching_approval(
    state: &AppState,
    principal: &Principal,
    server_id: Uuid,
    tool_name: &str,
    schema_sha256: &str,
    jcs_args_hash: &str,
) -> bool {
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return false;
    };
    type ApprovalRow = (Uuid, i32, String, String, DateTime<Utc>);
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
