//! One tenant MCP policy, one live tool state, one decision function.
//!
//! Dispatch, the Tool Playground preview, direct sealed execution, and catalog sync all read the
//! same rows here, so a control an admin flips (disable the server, disable a catalog entry,
//! tighten the origin allowlist, revoke a delegation, turn on the write floor) takes effect on
//! every path at the next call. Nothing in this module may fall back to a default on a database
//! error: a failed policy read is a refusal, not a permissive default.

use agents_db::TenantTx;
use agents_db::rbac::{OrgUnitStore, RbacStore};
use agents_kernel::{ApiError, UserId};
use axum::http::Uri;
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use crate::routes_workspace::common::internal;

/// Effective tenant MCP governance policy. A missing row means the safe defaults below.
#[derive(Debug, Clone)]
pub(crate) struct McpPolicy {
    pub allow_personal_servers: bool,
    pub require_approval_for_writes: bool,
    pub allow_shared_delegation: bool,
    pub allowed_origins: Vec<String>,
    /// Built-in catalog entries an admin switched off for the whole tenant.
    pub disabled_catalog_ids: Vec<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub updated_by: Option<Uuid>,
}

impl Default for McpPolicy {
    fn default() -> Self {
        Self {
            allow_personal_servers: true,
            require_approval_for_writes: true,
            allow_shared_delegation: false,
            allowed_origins: Vec::new(),
            disabled_catalog_ids: Vec::new(),
            updated_at: None,
            updated_by: None,
        }
    }
}

/// Loads the tenant policy row. `McpPolicy::default()` applies ONLY when the row is absent.
pub(crate) async fn load_mcp_policy(tx: &mut TenantTx<'_>) -> Result<McpPolicy, ApiError> {
    type Row = (
        bool,
        bool,
        bool,
        Vec<String>,
        Vec<String>,
        Option<Uuid>,
        DateTime<Utc>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT allow_personal_servers, require_approval_for_writes, allow_shared_delegation, \
                allowed_origins, disabled_catalog_ids, updated_by, updated_at \
         FROM tenant_mcp_policies WHERE tenant_id = $1",
    )
    .bind(tx.tenant_id().as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(match row {
        Some((
            allow_personal_servers,
            require_approval_for_writes,
            allow_shared_delegation,
            allowed_origins,
            disabled_catalog_ids,
            updated_by,
            updated_at,
        )) => McpPolicy {
            allow_personal_servers,
            require_approval_for_writes,
            allow_shared_delegation,
            allowed_origins,
            disabled_catalog_ids,
            updated_at: Some(updated_at),
            updated_by,
        },
        None => McpPolicy::default(),
    })
}

/// Returns the lowercased `scheme://authority` origin of an endpoint, if it has one.
#[must_use]
pub(crate) fn endpoint_origin(endpoint: &str) -> Option<String> {
    let uri = endpoint.trim().parse::<Uri>().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let authority = uri.authority()?.as_str().to_ascii_lowercase();
    Some(format!("{scheme}://{authority}"))
}

/// Empty allowlist = any public origin is allowed; otherwise the endpoint origin must match.
#[must_use]
pub(crate) fn endpoint_allowed_by_policy(endpoint: &str, allowed_origins: &[String]) -> bool {
    if allowed_origins.is_empty() {
        return true;
    }
    let Some(origin) = endpoint_origin(endpoint) else {
        return false;
    };
    allowed_origins.iter().any(|allowed| {
        let normalized = allowed.trim().trim_end_matches('/').to_ascii_lowercase();
        !normalized.is_empty() && normalized == origin
    })
}

/// An allowlist entry must be a bare HTTPS origin: no path, no credentials, no plain HTTP.
#[must_use]
pub(crate) fn valid_origin(value: &str) -> bool {
    let trimmed = value.trim().trim_end_matches('/');
    endpoint_origin(trimmed).is_some_and(|origin| {
        origin.starts_with("https://") && trimmed.eq_ignore_ascii_case(&origin)
    })
}

pub(crate) async fn is_tenant_admin(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
) -> Result<bool, ApiError> {
    let role: Option<String> = sqlx::query_scalar(
        "SELECT role_slug FROM tenant_memberships \
         WHERE tenant_id = $1 AND user_id = $2 AND status = 'active'",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if matches!(role.as_deref(), Some("owner" | "admin")) {
        return Ok(true);
    }
    let capabilities = RbacStore::compute_capabilities(tx, user_id)
        .await
        .map_err(|_| internal())?;
    Ok(capabilities.permissions.iter().any(|permission| {
        matches!(
            permission.as_str(),
            // `*` is the wildcard every `RbacStore::authorize` check already honours; without it a
            // wildcard role could pass a resource check but not an admin-policy route.
            "*" | "tenant.admin" | "mcp.admin" | "mcp.write" | "sso.write" | "users.manage"
        )
    }))
}

/// Every live field a dispatch decision needs, read in one transaction from the real rows.
#[derive(Debug, Clone)]
pub(crate) struct McpToolLiveState {
    pub tool_id: Uuid,
    pub server_id: Uuid,
    pub server_name: String,
    pub tool_name: String,
    pub description: String,
    pub endpoint_url: String,
    pub credential_mode: String,
    pub is_enabled: bool,
    pub catalog_id: Option<String>,
    pub approved_schema_sha256: String,
    pub observed_schema_sha256: String,
    pub catalog_state: String,
    pub input_schema: Value,
    pub pinned_params: Value,
    pub approval_policy: String,
    pub capability_classification: String,
    pub security_revision: i64,
    pub is_delegated_enabled: bool,
    pub delegation_active: bool,
    pub policy: McpPolicy,
}

impl McpToolLiveState {
    /// Whether a human must approve this call before it runs.
    ///
    /// The tenant write floor is fail-safe: any classification other than an explicit admin
    /// `read_only` needs approval, including `unknown`. Upstream `readOnlyHint` is never consulted
    /// here, because it is remote-controlled evidence rather than an authorization decision.
    #[must_use]
    pub fn requires_approval(&self, force_approval: bool) -> bool {
        self.requires_approval_with(force_approval, None)
    }

    /// The same decision, composed with an agent profile's per-tool HITL choice for this turn.
    ///
    /// The tenant floor always wins: a pipeline step's own gate (`force_approval`) and
    /// `require_approval_for_writes` on a non-`read_only` tool can never be weakened. A profile can
    /// therefore tighten any tool to `ask`, or select `automatic` only where the floor already
    /// leaves the call open (a `read_only` tool, or a tenant that turned the write floor off).
    /// `disabled` never reaches this decision: dispatch refuses it first and the resolver drops it.
    #[must_use]
    pub fn requires_approval_with(
        &self,
        force_approval: bool,
        agent_override: Option<AgentToolPolicyOverride>,
    ) -> bool {
        if force_approval {
            return true;
        }
        match agent_override {
            Some(AgentToolPolicyOverride::Ask | AgentToolPolicyOverride::Disabled) => true,
            Some(AgentToolPolicyOverride::Automatic) => {
                // `automatic` is only honored where the tenant floor already leaves the call open:
                // a `read_only` tool, or a tenant that switched `require_approval_for_writes` off.
                self.policy.require_approval_for_writes
                    && self.capability_classification != "read_only"
            }
            Some(AgentToolPolicyOverride::Inherit) | None => {
                self.approval_policy == "ask"
                    || (self.policy.require_approval_for_writes
                        && self.capability_classification != "read_only")
            }
        }
    }

    #[must_use]
    pub fn drift_detected(&self) -> bool {
        self.catalog_state != "active" || self.approved_schema_sha256 != self.observed_schema_sha256
    }
}

/// An agent profile's HITL choice for one tool in one turn.
///
/// `Inherit` is the server/tool policy; `Disabled` removes the tool from the turn entirely (the
/// dispatch path also refuses it, so a stale alias cannot slip through).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentToolPolicyOverride {
    Inherit,
    Automatic,
    Ask,
    Disabled,
}

impl AgentToolPolicyOverride {
    #[must_use]
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "inherit" => Some(Self::Inherit),
            "automatic" => Some(Self::Automatic),
            "ask" => Some(Self::Ask),
            "disabled" => Some(Self::Disabled),
            _ => None,
        }
    }
}

/// A policy refusal: a stable `code` for the client, and a human sentence for the transcript.
#[derive(Debug, Clone)]
pub(crate) struct McpPolicyRefusal {
    pub code: &'static str,
    pub message: String,
}

impl McpPolicyRefusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Reads the live tool/server/policy/delegation state for one tool.
///
/// Returns `Ok(None)` when the tool does not exist or the caller may no longer view its server.
/// A database failure is propagated, never turned into a permissive default.
pub(crate) async fn load_live_tool_state(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    server_id: Uuid,
    tool_id: Uuid,
) -> Result<Option<McpToolLiveState>, ApiError> {
    if !crate::routes_kb_mcp::mcp_grants::server_viewable(tx, user_id, server_id).await? {
        return Ok(None);
    }
    #[derive(Debug, sqlx::FromRow)]
    struct LiveRow {
        server_name: String,
        endpoint_url: String,
        credential_mode: String,
        is_enabled: bool,
        catalog_id: Option<String>,
        tool_name: String,
        description: String,
        approved_schema_sha256: String,
        input_schema: Value,
        pinned_params: Value,
        approval_policy: String,
        catalog_state: String,
        security_revision: i64,
        owner_user_id: Option<Uuid>,
        is_delegated_enabled: bool,
        capability_classification: String,
        observed_schema_sha256: String,
    }
    let row: Option<LiveRow> = sqlx::query_as(
        "SELECT s.name AS server_name, s.endpoint_url, s.credential_mode, s.is_enabled, \
                s.catalog_id, t.tool_name, t.description, t.approved_schema_sha256, \
                t.input_schema, t.pinned_params, t.approval_policy, t.catalog_state, \
                s.security_revision, s.owner_user_id, \
                t.is_delegated_enabled, t.capability_classification, t.observed_schema_sha256 \
         FROM mcp_tools t \
         JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
         WHERE t.id = $1 AND s.id = $2 AND t.tenant_id = $3",
    )
    .bind(tool_id)
    .bind(server_id)
    .bind(tx.tenant_id().as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some(row) = row else {
        return Ok(None);
    };
    let policy = load_mcp_policy(tx).await?;
    // The credential owner never needs a delegation to use their own credentials; everyone else
    // does, and only while the delegation is active.
    let is_owner = row.owner_user_id == Some(user_id.as_uuid());
    let delegation_active = if is_owner {
        true
    } else if row.is_delegated_enabled {
        let units = OrgUnitStore::user_org_unit_ancestors(tx, user_id)
            .await
            .map_err(|_| internal())?;
        delegation_active(tx, server_id, tool_id, row.owner_user_id, user_id, &units).await?
    } else {
        false
    };
    Ok(Some(McpToolLiveState {
        tool_id,
        server_id,
        server_name: row.server_name,
        endpoint_url: row.endpoint_url,
        credential_mode: row.credential_mode,
        is_enabled: row.is_enabled,
        catalog_id: row.catalog_id,
        tool_name: row.tool_name,
        description: row.description,
        approved_schema_sha256: row.approved_schema_sha256,
        input_schema: row.input_schema,
        pinned_params: row.pinned_params,
        approval_policy: row.approval_policy,
        catalog_state: row.catalog_state,
        security_revision: row.security_revision,
        is_delegated_enabled: row.is_delegated_enabled,
        capability_classification: row.capability_classification,
        observed_schema_sha256: row.observed_schema_sha256,
        delegation_active,
        policy,
    }))
}

/// True when an active, unexpired delegation covers this caller for this server/tool.
async fn delegation_active(
    tx: &mut TenantTx<'_>,
    server_id: Uuid,
    tool_id: Uuid,
    owner_user_id: Option<Uuid>,
    user_id: UserId,
    units: &[Uuid],
) -> Result<bool, ApiError> {
    let owner_id = owner_user_id.unwrap_or(user_id.as_uuid());
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM mcp_delegations d \
          WHERE d.tenant_id = $1 AND d.server_id = $2 \
            AND (d.tool_id IS NULL OR d.tool_id = $3) \
            AND d.owner_user_id = $4 AND d.revoked_at IS NULL \
            AND (d.expires_at IS NULL OR d.expires_at > now()) \
            AND ((d.grantee_principal_kind = 'tenant' AND d.grantee_principal_id = d.tenant_id) \
                 OR (d.grantee_principal_kind = 'user' AND d.grantee_principal_id = $5) \
                 OR (d.grantee_principal_kind = 'org_unit' \
                     AND d.grantee_principal_id = ANY($6))))",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(server_id)
    .bind(tool_id)
    .bind(owner_id)
    .bind(user_id.as_uuid())
    .bind(units)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())
}

/// The single refusal ladder applied before any credential is resolved or any socket is opened.
///
/// Order matters: the cheapest and most explicit control wins, and a disabled server is never
/// reported as a policy detail of the tool it hosts.
#[must_use]
pub(crate) fn evaluate_dispatch_policy(state: &McpToolLiveState) -> Option<McpPolicyRefusal> {
    if !state.is_enabled {
        return Some(McpPolicyRefusal::new(
            "mcp_server_disabled",
            format!("MCP server '{}' is disabled", state.server_name),
        ));
    }
    if let Some(catalog_id) = state.catalog_id.as_deref()
        && state
            .policy
            .disabled_catalog_ids
            .iter()
            .any(|disabled| disabled.eq_ignore_ascii_case(catalog_id))
    {
        return Some(McpPolicyRefusal::new(
            "mcp_integration_disabled",
            format!("MCP integration '{catalog_id}' is disabled by the workspace policy"),
        ));
    }
    if !state.endpoint_url.is_empty()
        && !endpoint_allowed_by_policy(&state.endpoint_url, &state.policy.allowed_origins)
    {
        return Some(McpPolicyRefusal::new(
            "mcp_origin_blocked",
            format!(
                "MCP server '{}' is not allowed by the tenant origin policy",
                state.server_name
            ),
        ));
    }
    if state.approval_policy == "disabled" {
        return Some(McpPolicyRefusal::new(
            "mcp_tool_disabled",
            format!("MCP tool '{}' is disabled", state.tool_name),
        ));
    }
    if state.credential_mode == "shared_individual"
        && (!state.policy.allow_shared_delegation
            || !state.is_delegated_enabled
            || !state.delegation_active)
    {
        return Some(McpPolicyRefusal::new(
            "mcp_delegation_not_authorized",
            format!(
                "Shared individual credentials for '{}' are not delegated to you",
                state.server_name
            ),
        ));
    }
    if state.drift_detected() {
        return Some(McpPolicyRefusal::new(
            "mcp_schema_drift_detected",
            format!(
                "Schema drift detected on {}; re-sync and re-approve required",
                state.tool_name
            ),
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live_state(classification: &str, policy: McpPolicy) -> McpToolLiveState {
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
            approved_schema_sha256: "a".to_owned(),
            observed_schema_sha256: "a".to_owned(),
            catalog_state: "active".to_owned(),
            input_schema: Value::Null,
            pinned_params: Value::Null,
            approval_policy: "automatic".to_owned(),
            capability_classification: classification.to_owned(),
            security_revision: 1,
            is_delegated_enabled: false,
            delegation_active: false,
            policy,
        }
    }

    #[test]
    fn agent_profile_tightens_but_never_weakens_the_tenant_floor() {
        let read_only = live_state("read_only", McpPolicy::default());
        // A profile may force a prompt even for a read-only tool.
        assert!(read_only.requires_approval_with(false, Some(AgentToolPolicyOverride::Ask)));
        // A profile may not turn a read-only tool off in place of a refusal, but the override is
        // still conservative here; dispatch refuses `Disabled` before this decision.
        assert!(read_only.requires_approval_with(false, Some(AgentToolPolicyOverride::Disabled)));
        assert!(!read_only.requires_approval_with(false, Some(AgentToolPolicyOverride::Automatic)));
        assert!(!read_only.requires_approval(false));

        // The tenant write floor on a write tool cannot be weakened by `automatic`.
        let write = live_state("write", McpPolicy::default());
        assert!(write.requires_approval_with(false, Some(AgentToolPolicyOverride::Automatic)));

        // With the floor off, a profile may select automatic for a write tool.
        let no_floor = live_state(
            "write",
            McpPolicy {
                require_approval_for_writes: false,
                ..McpPolicy::default()
            },
        );
        assert!(!no_floor.requires_approval_with(false, Some(AgentToolPolicyOverride::Automatic)));
        // ...but a pipeline's own gate still wins over every profile choice.
        assert!(no_floor.requires_approval_with(true, Some(AgentToolPolicyOverride::Automatic)));
    }

    #[test]
    fn override_policy_parses_only_the_four_documented_values() {
        assert_eq!(
            AgentToolPolicyOverride::parse("inherit"),
            Some(AgentToolPolicyOverride::Inherit)
        );
        assert_eq!(
            AgentToolPolicyOverride::parse("automatic"),
            Some(AgentToolPolicyOverride::Automatic)
        );
        assert_eq!(
            AgentToolPolicyOverride::parse("ask"),
            Some(AgentToolPolicyOverride::Ask)
        );
        assert_eq!(
            AgentToolPolicyOverride::parse("disabled"),
            Some(AgentToolPolicyOverride::Disabled)
        );
        assert_eq!(AgentToolPolicyOverride::parse("always"), None);
    }

    #[test]
    fn write_floor_requires_approval_for_every_non_read_only_classification() {
        for classification in ["write", "destructive", "unknown"] {
            let state = live_state(classification, McpPolicy::default());
            assert!(
                state.requires_approval(false),
                "{classification} must need approval"
            );
        }
        let read_only = live_state("read_only", McpPolicy::default());
        assert!(!read_only.requires_approval(false));
        assert!(read_only.requires_approval(true));
    }

    #[test]
    fn write_floor_can_be_turned_off_by_policy_but_ask_still_wins() {
        let policy = McpPolicy {
            require_approval_for_writes: false,
            ..McpPolicy::default()
        };
        let state = live_state("destructive", policy);
        assert!(!state.requires_approval(false));
        let mut ask = state.clone();
        ask.approval_policy = "ask".to_owned();
        assert!(ask.requires_approval(false));
    }

    #[test]
    fn disabled_server_catalog_and_origin_are_each_refused() {
        let mut state = live_state("read_only", McpPolicy::default());
        assert!(evaluate_dispatch_policy(&state).is_none());

        state.is_enabled = false;
        assert_eq!(
            evaluate_dispatch_policy(&state).map(|refusal| refusal.code),
            Some("mcp_server_disabled")
        );

        state.is_enabled = true;
        state.catalog_id = Some("linear".to_owned());
        state.policy.disabled_catalog_ids = vec!["linear".to_owned()];
        assert_eq!(
            evaluate_dispatch_policy(&state).map(|refusal| refusal.code),
            Some("mcp_integration_disabled")
        );

        state.policy.disabled_catalog_ids.clear();
        state.policy.allowed_origins = vec!["https://other.example".to_owned()];
        assert_eq!(
            evaluate_dispatch_policy(&state).map(|refusal| refusal.code),
            Some("mcp_origin_blocked")
        );
    }

    #[test]
    fn shared_individual_requires_policy_flag_and_an_active_delegation() {
        let mut state = live_state("read_only", McpPolicy::default());
        state.credential_mode = "shared_individual".to_owned();
        state.is_delegated_enabled = true;
        assert_eq!(
            evaluate_dispatch_policy(&state).map(|refusal| refusal.code),
            Some("mcp_delegation_not_authorized")
        );
        state.policy.allow_shared_delegation = true;
        assert_eq!(
            evaluate_dispatch_policy(&state).map(|refusal| refusal.code),
            Some("mcp_delegation_not_authorized")
        );
        state.delegation_active = true;
        assert!(evaluate_dispatch_policy(&state).is_none());
    }

    #[test]
    fn drift_and_removed_states_refuse_dispatch() {
        let mut state = live_state("read_only", McpPolicy::default());
        state.observed_schema_sha256 = "b".to_owned();
        assert_eq!(
            evaluate_dispatch_policy(&state).map(|refusal| refusal.code),
            Some("mcp_schema_drift_detected")
        );
        state.observed_schema_sha256 = state.approved_schema_sha256.clone();
        state.catalog_state = "removed".to_owned();
        assert_eq!(
            evaluate_dispatch_policy(&state).map(|refusal| refusal.code),
            Some("mcp_schema_drift_detected")
        );
    }

    #[test]
    fn origin_allowlist_is_strict_when_non_empty() {
        let allowed = vec!["https://allowed.example".to_owned()];
        assert!(endpoint_allowed_by_policy(
            "https://allowed.example/mcp",
            &allowed
        ));
        assert!(endpoint_allowed_by_policy(
            "https://ALLOWED.example/mcp",
            &allowed
        ));
        assert!(!endpoint_allowed_by_policy(
            "https://evil.example/mcp",
            &allowed
        ));
        assert!(!endpoint_allowed_by_policy(
            "https://allowed.example.evil.com/mcp",
            &allowed
        ));
        assert!(endpoint_allowed_by_policy("https://any.example/mcp", &[]));
    }

    #[test]
    fn policy_origins_require_https_without_a_path() {
        assert!(valid_origin("https://allowed.example"));
        assert!(!valid_origin("http://allowed.example"));
        assert!(!valid_origin("https://allowed.example/path"));
    }
}
