//! Whether an agent still has an MCP server, asked again at the moment of each call.
//!
//! A turn picks its tools once, then may run for minutes, and an approval waits longer still. A
//! server detached or switched off for the agent meanwhile must not be called for it any more.

use std::collections::{BTreeMap, HashMap};

use agents_db::TenantTx;
use agents_kernel::ApiError;
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::mcp_policy::{AgentToolPolicyOverride, McpPolicyRefusal};
use crate::routes_prisms_billing::agent_mcp_profiles::AgentMcpToolOverrideDto;
use crate::routes_workspace::common::internal;

/// One server as an agent had it when its tools were picked.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AgentBinding {
    pub agent_id: Uuid,
    /// When the server had last been detached by then. Any other value later means it was detached
    /// since, which holds for a tool from a profile and for one a version lists directly.
    pub detached_at: Option<DateTime<Utc>>,
}

/// An agent's detachments, read before its tools are: one that lands between the two reads then
/// shows up as a change instead of passing for old.
#[derive(Debug, Default)]
pub(crate) struct AgentBindings {
    pub agent_id: Option<Uuid>,
    detached: HashMap<Uuid, DateTime<Utc>>,
}

impl AgentBindings {
    pub(crate) async fn read(
        tx: &mut TenantTx<'_>,
        agent_id: Option<Uuid>,
    ) -> Result<Self, ApiError> {
        let detached: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
            "SELECT server_id, detached_at FROM agent_mcp_detachments WHERE agent_id = $1",
        )
        .bind(agent_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        Ok(Self {
            agent_id,
            detached: detached.into_iter().collect(),
        })
    }

    pub(crate) fn of(&self, server_id: Uuid) -> Option<AgentBinding> {
        self.agent_id.map(|agent_id| AgentBinding {
            agent_id,
            detached_at: self.detached.get(&server_id).copied(),
        })
    }
}

/// What an agent's profile says about one tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProfileVerdict {
    Off,
    /// The profile's own approval choice, or `None` for the server's.
    On(Option<AgentToolPolicyOverride>),
}

#[must_use]
pub(crate) fn profile_verdict(
    is_enabled: bool,
    hitl_policy: &str,
    overrides: &BTreeMap<Uuid, AgentMcpToolOverrideDto>,
    tool_id: Uuid,
) -> ProfileVerdict {
    if !is_enabled || hitl_policy == "disabled" {
        return ProfileVerdict::Off;
    }
    let over = overrides.get(&tool_id);
    let own = over.and_then(|over| over.approval_policy.as_deref());
    if own == Some("disabled") || over.is_some_and(|over| over.enabled == Some(false)) {
        return ProfileVerdict::Off;
    }
    let choice = |value: &str| {
        AgentToolPolicyOverride::parse(value)
            .filter(|policy| *policy != AgentToolPolicyOverride::Inherit)
    };
    ProfileVerdict::On(own.and_then(choice).or_else(|| choice(hitl_policy)))
}

/// Reads the binding as it is now: the approval choice that applies, or why the call is refused.
///
/// A server detached and attached again counts as detached: what was asked before that was asked of
/// an agent that then lost it, and a new answer or approval is one click away.
pub(crate) async fn check_agent_binding(
    tx: &mut TenantTx<'_>,
    binding: AgentBinding,
    server_id: Uuid,
    tool_id: Uuid,
) -> Result<Result<Option<AgentToolPolicyOverride>, McpPolicyRefusal>, ApiError> {
    #[derive(sqlx::FromRow)]
    struct Now {
        detached_at: Option<DateTime<Utc>>,
        is_enabled: Option<bool>,
        hitl_policy: Option<String>,
        tool_overrides_json: Option<Jsonb<BTreeMap<Uuid, AgentMcpToolOverrideDto>>>,
    }
    // One statement, so a detach cannot land between its two halves.
    let now: Now = sqlx::query_as(
        "SELECT d.detached_at, p.is_enabled, p.hitl_policy, p.tool_overrides_json \
         FROM (VALUES ($1::uuid, $2::uuid)) AS asked (agent_id, server_id) \
         LEFT JOIN agent_mcp_detachments d USING (agent_id, server_id) \
         LEFT JOIN agent_mcp_profiles p USING (agent_id, server_id)",
    )
    .bind(binding.agent_id)
    .bind(server_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if now.detached_at != binding.detached_at {
        return Ok(Err(McpPolicyRefusal {
            code: "mcp_server_detached",
            message: "This server was detached from this agent".to_owned(),
        }));
    }
    let (Some(is_enabled), Some(hitl_policy), Some(overrides)) =
        (now.is_enabled, now.hitl_policy, now.tool_overrides_json)
    else {
        return Ok(Ok(None));
    };
    Ok(
        match profile_verdict(is_enabled, &hitl_policy, &overrides.0, tool_id) {
            ProfileVerdict::On(choice) => Ok(choice),
            ProfileVerdict::Off => Err(McpPolicyRefusal {
                code: "mcp_tool_disabled",
                message: "This tool is switched off for this agent".to_owned(),
            }),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn over(enabled: Option<bool>, policy: Option<&str>) -> AgentMcpToolOverrideDto {
        AgentMcpToolOverrideDto {
            enabled,
            approval_policy: policy.map(str::to_owned),
        }
    }

    #[test]
    fn a_tools_own_choice_wins_over_the_profiles() {
        use AgentToolPolicyOverride::{Ask, Automatic};
        let tool = Uuid::now_v7();
        let verdict = |enabled, hitl: &str, own: Option<AgentMcpToolOverrideDto>| {
            let overrides = own.map(|own| (tool, own)).into_iter().collect();
            profile_verdict(enabled, hitl, &overrides, tool)
        };
        assert_eq!(verdict(true, "inherit", None), ProfileVerdict::On(None));
        assert_eq!(verdict(true, "ask", None), ProfileVerdict::On(Some(Ask)));
        assert_eq!(
            verdict(true, "ask", Some(over(None, Some("automatic")))),
            ProfileVerdict::On(Some(Automatic))
        );
        assert_eq!(
            verdict(true, "ask", Some(over(Some(true), Some("inherit")))),
            ProfileVerdict::On(Some(Ask))
        );
        for off in [
            verdict(false, "automatic", None),
            verdict(true, "disabled", Some(over(Some(true), Some("automatic")))),
            verdict(true, "automatic", Some(over(Some(false), None))),
            verdict(true, "automatic", Some(over(None, Some("disabled")))),
        ] {
            assert_eq!(off, ProfileVerdict::Off);
        }
    }
}
