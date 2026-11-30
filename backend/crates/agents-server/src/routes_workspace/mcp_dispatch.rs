//! Single-boundary live MCP tool dispatch, schema pinning, single-use approval verification,
//! and privacy-preserving tool telemetry (`agent_tool_events`).
//!
//! All outbound JSON-RPC calls execute strictly OUTSIDE Postgres `TenantTx` and route through
//! `agents-mcp::McpHttpClient` (with connection-time `agents-egress` DNS pinning).

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId};
use agents_mcp::{
    ApprovalBinding, McpHttpClient, ToolSchemaPin, canonical_json, compute_schema_hash,
    prepare_tool_arguments, sha256_hex, verify_approval_binding,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::routes_kb_mcp::visible_resource_ids;
use crate::routes_prisms_billing::shared::{authorize, resource_request, tenant_tx};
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
    let visible_servers = visible_resource_ids(tx, user, "mcp", "mcp_server", &[]).await?;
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

/// Executes a live MCP tool through the unified authorization, schema-pinning, single-use
/// approval, and connection-time egress boundary.
pub(crate) async fn dispatch_mcp_tool(
    state: &AppState,
    principal: &Principal,
    tool: &AuthorizedMcpTool,
    raw_args: &Value,
) -> McpDispatchOutcome {
    // 1. Short TenantTx: re-verify actor authorization & live DB state (fail closed on revocation).
    type LiveMcpRow = (bool, String, String, String, Value, Value, bool, String);
    let live_row: Result<LiveMcpRow, McpDispatchOutcome> = async {
        let mut tx =
            tenant_tx(state, principal)
                .await
                .map_err(|_| McpDispatchOutcome::Executed {
                    ok: false,
                    summary: "Database error verifying MCP authorization".to_owned(),
                    payload: json!({ "error": "mcp_authz_internal" }),
                })?;
        let auth_req = resource_request(
            principal.user_id,
            "mcp",
            "mcp_server",
            tool.server_id,
            "view",
            AccessLevel::View,
        );
        if authorize(&mut tx, &auth_req, ErrorCode::NotFound)
            .await
            .is_err()
        {
            return Err(McpDispatchOutcome::Executed {
                ok: false,
                summary: "Access to MCP server was revoked".to_owned(),
                payload: json!({ "error": "mcp_access_revoked" }),
            });
        }
        let row: Option<LiveMcpRow> = sqlx::query_as(
            "SELECT s.is_enabled, s.endpoint_url, s.credential_mode, \
                    t.schema_sha256, t.input_schema, t.pinned_params, \
                    t.is_delegated_enabled, t.approval_policy \
             FROM mcp_tools t \
             JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
             WHERE t.id = $1 AND s.id = $2",
        )
        .bind(tool.tool_id)
        .bind(tool.server_id)
        .fetch_optional(tx.conn())
        .await
        .ok()
        .flatten();
        let _ = tx.commit().await;
        match row {
            Some(r) => Ok(r),
            None => Err(McpDispatchOutcome::Executed {
                ok: false,
                summary: "MCP tool no longer exists".to_owned(),
                payload: json!({ "error": "mcp_tool_not_found" }),
            }),
        }
    }
    .await;

    let (
        is_enabled,
        endpoint_url,
        credential_mode,
        schema_sha256,
        input_schema,
        pinned_params_val,
        is_delegated_enabled,
        approval_policy,
    ) = match live_row {
        Ok(v) => v,
        Err(outcome) => return outcome,
    };

    if !is_enabled || approval_policy == "disabled" {
        return McpDispatchOutcome::Executed {
            ok: false,
            summary: format!("MCP tool '{}' is disabled", tool.tool_name),
            payload: json!({ "error": "mcp_tool_disabled" }),
        };
    }

    // 2. Enforce schema-pin & server-pinned parameters (blocks override attempts & schema drift).
    let pinned_map: Map<String, Value> = pinned_params_val.as_object().cloned().unwrap_or_default();
    let additional_forbidden = input_schema
        .get("additionalProperties")
        .and_then(Value::as_bool)
        == Some(false);
    let requires_delegation = credential_mode == "shared_individual";
    let pin = ToolSchemaPin {
        tool_name: tool.tool_name.clone(),
        schema_sha256: schema_sha256.clone(),
        additional_properties_forbidden: additional_forbidden,
        pinned_params: pinned_map,
        // `personal` and `tenant_service` run under caller/service scope; `shared_individual`
        // strictly requires explicit delegation approval (`is_delegated_enabled == true`).
        is_delegated_enabled: if requires_delegation {
            is_delegated_enabled
        } else {
            true
        },
    };
    let allowed_props = allowed_properties_from_schema(&input_schema);
    let prepared_args = match prepare_tool_arguments(&pin, &input_schema, raw_args, &allowed_props)
    {
        Ok(v) => v,
        Err(err) => {
            return McpDispatchOutcome::Executed {
                ok: false,
                summary: format!("MCP guard rejected call: {err}"),
                payload: json!({ "error": "mcp_guard_rejected", "detail": err.to_string() }),
            };
        }
    };

    // 3. Enforce single-use approval when `approval_policy == "ask"`.
    if approval_policy == "ask" {
        let jcs_hash = sha256_hex(&canonical_json(&prepared_args));
        let consumed = consume_matching_approval(
            state,
            principal,
            tool.server_id,
            &tool.tool_name,
            &schema_sha256,
            &jcs_hash,
        )
        .await;
        if !consumed {
            let approval_request = json!({
                "serverId": tool.server_id,
                "serverName": tool.server_name,
                "toolName": tool.tool_name,
                "toolSchemaSha256": schema_sha256,
                "resourceVersion": 1,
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

    // 4. Execute live MCP JSON-RPC `tools/call` strictly OUTSIDE TenantTx with egress pinning.
    let client =
        match McpHttpClient::connect(&endpoint_url, None, state.allow_loopback_mcp_for_tests).await
        {
            Ok(c) => c,
            Err(err) => {
                return McpDispatchOutcome::Executed {
                    ok: false,
                    summary: format!("MCP connection blocked: {err}"),
                    payload: json!({ "error": "mcp_connect_failed", "detail": err.to_string() }),
                };
            }
        };

    // Verify live upstream schema matches pin when server exposes tools/list (fail closed on drift).
    if let Ok(remote_tools) = client.list_tools().await
        && let Some(remote_tool) = remote_tools.iter().find(|t| t.name == tool.tool_name)
    {
        let live_schema = remote_tool
            .input_schema
            .clone()
            .unwrap_or_else(|| json!({}));
        if compute_schema_hash(&live_schema) != schema_sha256 {
            // Auto-disable delegation in DB on schema drift.
            if let Ok(mut tx) = tenant_tx(state, principal).await {
                let _ = sqlx::query(
                    "UPDATE mcp_tools SET is_delegated_enabled = false, updated_at = now() \
                     WHERE id = $1",
                )
                .bind(tool.tool_id)
                .execute(tx.conn())
                .await;
                let _ = tx.commit().await;
            }
            return McpDispatchOutcome::Executed {
                ok: false,
                summary: format!(
                    "Schema drift detected on {}; re-sync required",
                    tool.tool_name
                ),
                payload: json!({ "error": "mcp_schema_drift_detected" }),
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
        Err(err) => McpDispatchOutcome::Executed {
            ok: false,
            summary: format!("MCP call failed: {err}"),
            payload: json!({ "error": "mcp_call_failed", "detail": err.to_string() }),
        },
    }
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
