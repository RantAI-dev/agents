//! The one place an outbound MCP `tools/call` actually happens.
//!
//! Every path (chat, pipeline, agent test, playground, direct sealed execution) reaches the wire
//! through [`execute_prepared_call`], so the live-schema check, the drift policy, and the response
//! shape cannot diverge between features.
//!
//! Drift policy, precisely:
//! - `list_tools` FAILED (timeout, 401/403, 429, 5xx, decode): the call fails with
//!   `mcp_discovery_failed` and NOTHING is written. A transient outage must never poison the
//!   catalog for every other member of the tenant.
//! - `list_tools` SUCCEEDED but the walk was incomplete, or the tool is missing from it: fail
//!   closed without writing drift, because an incomplete list is not evidence of removal.
//! - `list_tools` SUCCEEDED, the tool is present, and its hash differs from the approved pin: that
//!   IS drift, so it is recorded (with the observed schema) and the call is refused.

use agents_auth::sessions::Principal;
use agents_mcp::{McpHttpClient, compute_schema_hash};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::AppState;
use crate::routes_kb_mcp::agent_binding::{AgentBinding, check_agent_binding};
use crate::routes_kb_mcp::mcp_connections::resolve_mcp_credentials;
use crate::routes_kb_mcp::mcp_live_cache;
use crate::routes_kb_mcp::mcp_policy::{McpPolicyRefusal, McpToolLiveState};
use crate::routes_kb_mcp::pipeline_sources::{SOURCE_LOST, lost_origins};
use crate::routes_prisms_billing::shared::tenant_tx;

/// Result of one outbound call, already shaped for a tool result payload.
pub(crate) struct PreparedCallOutcome {
    pub ok: bool,
    pub summary: String,
    pub payload: Value,
}

impl PreparedCallOutcome {
    pub(crate) fn failure(code: &str, summary: String) -> Self {
        Self {
            ok: false,
            summary,
            payload: json!({ "error": code }),
        }
    }
}

/// Persists a genuine drift observation for one tool and disables its delegation.
///
/// Best effort by design: the caller is already refusing the call, and a failure to record the
/// observation must not turn a clear refusal into an internal error. The observation is only ever
/// written from a *successful* live listing.
async fn record_drift(
    state: &AppState,
    principal: &Principal,
    server_id: Uuid,
    tool_id: Uuid,
    observed_hash: Option<&str>,
    observed_schema: Option<&Value>,
) {
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE mcp_tools SET catalog_state = 'drift', \
             observed_schema_sha256 = COALESCE($2, observed_schema_sha256), \
             observed_input_schema = COALESCE($5, observed_input_schema), \
             is_delegated_enabled = false, updated_at = now() \
         WHERE tenant_id = $3 AND id = $1 AND server_id = $4",
    )
    .bind(tool_id)
    .bind(observed_hash)
    .bind(principal.tenant_id.as_uuid())
    .bind(server_id)
    .bind(observed_schema)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
    mcp_live_cache::invalidate_server(principal.tenant_id.as_uuid(), server_id);
}

/// Executes one authorized, validated tool call with the caller's resolved credentials.
///
/// `consented` says a person approved this very call. `pipeline_step` is the origin of a call that a
/// pipeline step makes, `{run_id}:{step_index}`.
pub(crate) async fn execute_prepared_call(
    state: &AppState,
    principal: &Principal,
    live: &McpToolLiveState,
    prepared_args: Value,
    agent: Option<AgentBinding>,
    consented: bool,
    pipeline_step: Option<&str>,
) -> PreparedCallOutcome {
    let credential = match resolve_mcp_credentials(state, principal, live.server_id).await {
        Ok(value) => value,
        Err(_) => {
            return PreparedCallOutcome::failure(
                "mcp_credentials_unavailable",
                format!(
                    "MCP credentials for '{}' could not be resolved",
                    live.server_name
                ),
            );
        }
    };
    if credential.auth_kind == "oauth2" && credential.status == "needs_reauth" {
        return PreparedCallOutcome::failure(
            "mcp_reauthentication_required",
            format!(
                "MCP OAuth connection for '{}' must be re-authorized",
                live.server_name
            ),
        );
    }
    let client = match McpHttpClient::connect(
        &live.endpoint_url,
        Some(credential.headers),
        state.allow_loopback_mcp_for_tests,
    )
    .await
    {
        Ok(client) => client,
        Err(err) => {
            return PreparedCallOutcome::failure(
                "mcp_connect_failed",
                format!("MCP connection blocked: {err}"),
            );
        }
    };

    let tenant = principal.tenant_id.as_uuid();
    let cache_scope = credential.scope_key;
    let listed = match mcp_live_cache::get(tenant, live.server_id, &cache_scope) {
        Some(tools) => Some((tools, true)),
        None => match client.list_tools().await {
            Ok(page) => {
                if page.complete {
                    mcp_live_cache::put(tenant, live.server_id, &cache_scope, page.tools.clone());
                }
                Some((page.tools, page.complete))
            }
            // A transient upstream failure is not drift: refuse this call and write nothing.
            Err(err) => {
                client.close_session().await;
                return PreparedCallOutcome::failure(
                    "mcp_discovery_failed",
                    format!(
                        "Could not verify the live schema for '{}': {err}",
                        live.tool_name
                    ),
                );
            }
        },
    };
    let Some((remote_tools, complete)) = listed else {
        client.close_session().await;
        return PreparedCallOutcome::failure(
            "mcp_discovery_failed",
            format!("Could not verify the live schema for '{}'", live.tool_name),
        );
    };

    let Some(remote_tool) = remote_tools.iter().find(|tool| tool.name == live.tool_name) else {
        client.close_session().await;
        if !complete {
            // An incomplete walk cannot prove the tool was removed, so it is not drift.
            return PreparedCallOutcome::failure(
                "mcp_discovery_failed",
                format!(
                    "Tool '{}' was not present in a truncated tools/list response",
                    live.tool_name
                ),
            );
        }
        record_drift(state, principal, live.server_id, live.tool_id, None, None).await;
        return PreparedCallOutcome::failure(
            "mcp_schema_drift_detected",
            format!(
                "Tool '{}' is no longer exposed by the MCP server",
                live.tool_name
            ),
        );
    };
    let live_schema = remote_tool
        .input_schema
        .clone()
        .unwrap_or_else(|| json!({}));
    let live_hash = compute_schema_hash(&live_schema);
    if live_hash != live.approved_schema_sha256 {
        client.close_session().await;
        record_drift(
            state,
            principal,
            live.server_id,
            live.tool_id,
            Some(&live_hash),
            Some(&live_schema),
        )
        .await;
        return PreparedCallOutcome::failure(
            "mcp_schema_drift_detected",
            format!(
                "Schema drift detected on {}; re-sync and re-approve required",
                live.tool_name
            ),
        );
    }

    // The handshake and the listing wait on the other side, long enough for the server to be
    // detached or for a source of the arguments to be lost. A cached listing skipped the handshake,
    // so it happens here and not after the check.
    if agent.is_some() || pipeline_step.is_some() {
        if let Err(err) = client.initialize().await {
            client.close_session().await;
            return PreparedCallOutcome::failure(
                "mcp_call_failed",
                format!("MCP call failed: {err}"),
            );
        }
        let refusal = async {
            if let Some(agent) = agent {
                still_allowed(state, principal, agent, live, consented).await?;
            }
            match pipeline_step {
                Some(step) => still_readable(state, principal, step).await,
                None => Ok(()),
            }
        };
        if let Err(refusal) = refusal.await {
            client.close_session().await;
            return PreparedCallOutcome::failure(refusal.code, refusal.message);
        }
    }

    let outcome = match client.call_tool(&live.tool_name, prepared_args).await {
        Ok(out) => {
            let ok = !out.is_error;
            let summary = if ok {
                format!("{} completed", live.tool_name)
            } else {
                format!("{} returned error", live.tool_name)
            };
            let mut payload = json!({
                "ok": ok,
                "tool": live.tool_name,
                "content": out.content,
            });
            if let Some(structured) = out.structured_content
                && let Some(object) = payload.as_object_mut()
            {
                object.insert("structuredContent".to_owned(), structured);
            }
            PreparedCallOutcome {
                ok,
                summary,
                payload,
            }
        }
        Err(err) => {
            PreparedCallOutcome::failure("mcp_call_failed", format!("MCP call failed: {err}"))
        }
    };
    // A completed `tools/call` may change the server's catalog (an integration that installs, a
    // workflow that publishes), so the next dispatch must re-verify instead of trusting the cache
    // that authorized THIS call.
    mcp_live_cache::invalidate_server(tenant, live.server_id);
    client.close_session().await;
    outcome
}

async fn still_allowed(
    state: &AppState,
    principal: &Principal,
    agent: AgentBinding,
    live: &McpToolLiveState,
    consented: bool,
) -> Result<(), McpPolicyRefusal> {
    let checked = async {
        let mut tx = tenant_tx(state, principal).await?;
        check_agent_binding(&mut tx, agent, live.server_id, live.tool_id).await
    };
    match checked.await {
        Ok(Ok(choice)) if !consented && live.requires_approval_with(false, choice) => {
            Err(McpPolicyRefusal {
                code: "mcp_approval_changed",
                message: "This tool now needs approval for this agent; call it again to ask"
                    .to_owned(),
            })
        }
        Ok(verdict) => verdict.map(|_| ()),
        Err(_) => Err(McpPolicyRefusal {
            code: "mcp_authz_internal",
            message: "Could not confirm that this agent still has the server".to_owned(),
        }),
    }
}

/// Whether the person who runs a pipeline can still read everything that this step was made from.
async fn still_readable(
    state: &AppState,
    principal: &Principal,
    step: &str,
) -> Result<(), McpPolicyRefusal> {
    let checked = async {
        let mut tx = tenant_tx(state, principal).await?;
        lost_origins(&mut tx, principal.user_id, std::iter::once(step)).await
    };
    match checked.await {
        Ok(lost) if lost.is_empty() => Ok(()),
        Ok(_) => Err(McpPolicyRefusal {
            code: "pipeline_source_lost",
            message: SOURCE_LOST.to_owned(),
        }),
        Err(_) => Err(McpPolicyRefusal {
            code: "mcp_authz_internal",
            message: "Could not confirm that the sources of this step can still be read".to_owned(),
        }),
    }
}

/// Builds the schema pin for a live tool state. Server-pinned parameters stay authoritative.
#[must_use]
pub(crate) fn schema_pin(live: &McpToolLiveState) -> agents_mcp::ToolSchemaPin {
    agents_mcp::ToolSchemaPin {
        tool_name: live.tool_name.clone(),
        schema_sha256: live.approved_schema_sha256.clone(),
        additional_properties_forbidden: live
            .input_schema
            .get("additionalProperties")
            .and_then(Value::as_bool)
            == Some(false),
        pinned_params: live
            .pinned_params
            .as_object()
            .cloned()
            .unwrap_or_else(Map::new),
        // Delegation authorization is evaluated by the policy ladder, not by the pin.
        is_delegated_enabled: true,
    }
}

/// Validates caller-supplied arguments against the live schema and injects pinned parameters.
///
/// # Errors
/// Returns an [`agents_mcp::McpGuardError`] when the arguments are malformed or violate the schema.
pub(crate) fn prepare_arguments(
    live: &McpToolLiveState,
    raw_args: &Value,
) -> Result<Value, agents_mcp::McpGuardError> {
    let allowed: Vec<&str> = live
        .input_schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|map| map.keys().map(String::as_str).collect())
        .unwrap_or_default();
    agents_mcp::prepare_tool_arguments(&schema_pin(live), &live.input_schema, raw_args, &allowed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live_state(schema: Value, pinned: Value) -> McpToolLiveState {
        McpToolLiveState {
            tool_id: Uuid::now_v7(),
            server_id: Uuid::now_v7(),
            server_name: "S".to_owned(),
            tool_name: "t".to_owned(),
            description: String::new(),
            endpoint_url: "https://tools.example/mcp".to_owned(),
            credential_mode: "tenant_service".to_owned(),
            is_enabled: true,
            catalog_id: None,
            approved_schema_sha256: compute_schema_hash(&schema),
            observed_schema_sha256: compute_schema_hash(&schema),
            catalog_state: "active".to_owned(),
            input_schema: schema,
            pinned_params: pinned,
            approval_policy: "automatic".to_owned(),
            capability_classification: "read_only".to_owned(),
            security_revision: 1,
            is_delegated_enabled: false,
            delegation_active: false,
            policy: crate::routes_kb_mcp::mcp_policy::McpPolicy::default(),
        }
    }

    #[test]
    fn prepare_arguments_injects_pinned_values_and_validates_types() {
        let schema = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        });
        let live = live_state(schema, json!({ "workspace": "w-1" }));
        let prepared = prepare_arguments(&live, &json!({ "query": "q" })).unwrap_or(Value::Null);
        assert_eq!(prepared.get("workspace"), Some(&json!("w-1")));
        assert!(prepare_arguments(&live, &json!({ "query": 7 })).is_err());
        assert!(prepare_arguments(&live, &json!({})).is_err());
    }

    #[test]
    fn drift_is_detected_when_the_approved_and_observed_hashes_differ() {
        let schema = json!({ "type": "object" });
        let mut live = live_state(schema, json!({}));
        live.observed_schema_sha256 = "other".to_owned();
        assert!(live.drift_detected());
    }
}
