//! Pure 5-layer authorization model (L1 Platform -> L2 Tenant -> L3 Role -> L4 Scope -> L5 Grant).
//!
//! Zero I/O: database queries hydrate `AuthzContext`, and this pure function decides allow/deny
//! identically for routes, SSE replay, queued jobs, and approved pipeline steps.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthzDecision {
    Allow,
    /// Caller cannot view the resource at all (mapped to HTTP 404 to prevent existence leaks).
    DenyNotFound,
    /// Caller can view the resource but lacks the requested mutating action (mapped to HTTP 403).
    DenyForbidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerGates {
    pub platform_enabled: bool,
    pub tenant_enabled: bool,
    pub role_allows_view: bool,
    pub role_allows_action: bool,
    pub scope_matches: bool,
    pub resource_grant_allows_view: bool,
    pub resource_grant_allows_action: bool,
}

/// Evaluates the 5-layer gate stack in strict order.
#[must_use]
pub const fn evaluate(gates: LayerGates) -> AuthzDecision {
    if !gates.platform_enabled || !gates.tenant_enabled {
        return AuthzDecision::DenyForbidden;
    }
    let can_view =
        gates.role_allows_view && gates.scope_matches && gates.resource_grant_allows_view;
    if !can_view {
        return AuthzDecision::DenyNotFound;
    }
    if gates.role_allows_action && gates.resource_grant_allows_action {
        AuthzDecision::Allow
    } else {
        AuthzDecision::DenyForbidden
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_not_found_for_no_view_and_forbidden_for_view_without_edit() {
        let base = LayerGates {
            platform_enabled: true,
            tenant_enabled: true,
            role_allows_view: true,
            role_allows_action: true,
            scope_matches: true,
            resource_grant_allows_view: true,
            resource_grant_allows_action: true,
        };
        assert_eq!(evaluate(base), AuthzDecision::Allow);
        assert_eq!(
            evaluate(LayerGates {
                resource_grant_allows_view: false,
                ..base
            }),
            AuthzDecision::DenyNotFound
        );
        assert_eq!(
            evaluate(LayerGates {
                resource_grant_allows_action: false,
                ..base
            }),
            AuthzDecision::DenyForbidden
        );
        assert_eq!(
            evaluate(LayerGates {
                tenant_enabled: false,
                ..base
            }),
            AuthzDecision::DenyForbidden
        );
    }
}
