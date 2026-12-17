//! 5-layer RBAC stores over the M1 identity schema.
//!
//! Every query runs inside a `TenantTx` pinned to `app.tenant_id`, so FORCE RLS isolates tenants
//! even if a caller omits a tenant predicate. Tenant IDs are still bound explicitly to keep the
//! SQL self-documenting and to make cross-tenant mistakes visible in review.

use std::collections::{BTreeMap, BTreeSet};

use agents_core::authz::{AuthzDecision, LayerGates, evaluate};
use agents_kernel::{TenantId, UserId};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{DbError, TenantTx};

/// Access level of a uniform L5 resource grant (mirrors the `access_level` CHECK).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AccessLevel {
    View,
    Edit,
    Admin,
}

impl AccessLevel {
    #[must_use]
    const fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Edit => "edit",
            Self::Admin => "admin",
        }
    }
}

/// Principal a resource grant is made to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    User,
    OrgUnit,
    Tenant,
}

impl PrincipalKind {
    #[must_use]
    const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::OrgUnit => "org_unit",
            Self::Tenant => "tenant",
        }
    }
}

/// Input to the single authorization path. L1/L2 are gated by `feature_key`, L3 by `permission`,
/// L4 by `target_org_unit_id`, and L5 by `(resource_kind, resource_id, required_level)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthzRequest {
    pub user_id: UserId,
    pub feature_key: String,
    pub permission: String,
    pub resource_kind: String,
    pub resource_id: Uuid,
    pub required_level: AccessLevel,
    pub target_org_unit_id: Option<Uuid>,
}

/// Effective feature/permission snapshot for `GET /v1/me/capabilities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapabilitiesResponse {
    pub tenant_id: TenantId,
    pub user_id: UserId,
    pub authz_epoch: i32,
    pub features: BTreeMap<String, bool>,
    pub permissions: Vec<String>,
}

/// Org hierarchy writes. Closure rows are maintained in the same transaction as the unit insert,
/// so a reader can never observe a unit without its transitive closure.
pub struct OrgUnitStore;

impl OrgUnitStore {
    /// Inserts a unit and atomically materializes `(self, 0)` plus every ancestor edge of `parent_id`.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or FK/RLS failure.
    pub async fn create_org_unit(
        tx: &mut TenantTx<'_>,
        parent_id: Option<Uuid>,
        name: &str,
    ) -> Result<Uuid, DbError> {
        let tenant_id = tx.tenant_id().as_uuid();
        let id = Uuid::now_v7();

        sqlx::query(
            "INSERT INTO org_units (id, tenant_id, parent_id, name) VALUES ($1, $2, $3, $4)",
        )
        .bind(id)
        .bind(tenant_id)
        .bind(parent_id)
        .bind(name)
        .execute(tx.conn())
        .await?;

        sqlx::query(
            "INSERT INTO org_unit_closure (tenant_id, ancestor_id, descendant_id, depth) \
             VALUES ($1, $2, $2, 0)",
        )
        .bind(tenant_id)
        .bind(id)
        .execute(tx.conn())
        .await?;

        sqlx::query(
            "INSERT INTO org_unit_closure (tenant_id, ancestor_id, descendant_id, depth) \
             SELECT tenant_id, ancestor_id, $2, depth + 1 \
             FROM org_unit_closure \
             WHERE tenant_id = $1 AND descendant_id = $3",
        )
        .bind(tenant_id)
        .bind(id)
        .bind(parent_id)
        .execute(tx.conn())
        .await?;

        Ok(id)
    }

    /// Adds a user to a unit. Idempotent so SCIM re-syncs cannot inflate membership rows.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or FK/RLS failure.
    pub async fn add_member(
        tx: &mut TenantTx<'_>,
        org_unit_id: Uuid,
        user_id: UserId,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO org_unit_members (tenant_id, org_unit_id, user_id) \
             VALUES ($1, $2, $3) \
             ON CONFLICT (tenant_id, org_unit_id, user_id) DO NOTHING",
        )
        .bind(tx.tenant_id().as_uuid())
        .bind(org_unit_id)
        .bind(user_id.as_uuid())
        .execute(tx.conn())
        .await?;
        Ok(())
    }

    /// All units the user belongs to plus every ancestor, via `org_unit_closure`.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn user_org_unit_ancestors(
        tx: &mut TenantTx<'_>,
        user_id: UserId,
    ) -> Result<Vec<Uuid>, DbError> {
        let rows: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT DISTINCT c.ancestor_id \
             FROM org_unit_closure c \
             WHERE c.tenant_id = $1 \
               AND c.descendant_id IN ( \
                 SELECT m.org_unit_id FROM org_unit_members m \
                 WHERE m.tenant_id = $1 AND m.user_id = $2)",
        )
        .bind(tx.tenant_id().as_uuid())
        .bind(user_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
        Ok(rows.into_iter().map(|(id,)| id).collect())
    }
}

/// Role/grant/feature writes plus the read path that hydrates the pure 5-layer evaluator.
pub struct RbacStore;

impl RbacStore {
    /// Creates a custom role with its permission set (`TEXT[]`).
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn create_role(
        tx: &mut TenantTx<'_>,
        slug: &str,
        name: &str,
        permissions: &[String],
    ) -> Result<Uuid, DbError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(tx.tenant_id().as_uuid())
        .bind(slug)
        .bind(name)
        .bind(permissions.to_vec())
        .execute(tx.conn())
        .await?;
        Ok(id)
    }

    /// Assigns a role tenant-wide (`org_unit_id = NULL`) or to one unit subtree.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or FK/RLS failure.
    pub async fn assign_role(
        tx: &mut TenantTx<'_>,
        user_id: UserId,
        role_id: Uuid,
        org_unit_id: Option<Uuid>,
    ) -> Result<Uuid, DbError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO role_assignments (id, tenant_id, user_id, role_id, org_unit_id) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(id)
        .bind(tx.tenant_id().as_uuid())
        .bind(user_id.as_uuid())
        .bind(role_id)
        .bind(org_unit_id)
        .execute(tx.conn())
        .await?;
        Ok(id)
    }

    /// Creates or raises an existing uniform L5 grant to `access_level`.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn upsert_resource_grant(
        tx: &mut TenantTx<'_>,
        resource_kind: &str,
        resource_id: Uuid,
        principal_kind: PrincipalKind,
        principal_id: Uuid,
        access_level: AccessLevel,
    ) -> Result<Uuid, DbError> {
        let id = Uuid::now_v7();
        let grant_id: Uuid = sqlx::query_scalar(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, $3, $4, $5, $6, $7) \
             ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id) \
             DO UPDATE SET access_level = EXCLUDED.access_level \
             RETURNING id",
        )
        .bind(id)
        .bind(tx.tenant_id().as_uuid())
        .bind(resource_kind)
        .bind(resource_id)
        .bind(principal_kind.as_str())
        .bind(principal_id)
        .bind(access_level.as_str())
        .fetch_one(tx.conn())
        .await?;
        Ok(grant_id)
    }

    /// Flips an L2 tenant feature (defaults to enabled when the row is absent).
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn set_tenant_feature(
        tx: &mut TenantTx<'_>,
        feature_key: &str,
        is_enabled: bool,
    ) -> Result<(), DbError> {
        sqlx::query(
            "INSERT INTO tenant_features (tenant_id, feature_key, is_enabled) \
             VALUES ($1, $2, $3) \
             ON CONFLICT (tenant_id, feature_key) \
             DO UPDATE SET is_enabled = EXCLUDED.is_enabled, updated_at = now()",
        )
        .bind(tx.tenant_id().as_uuid())
        .bind(feature_key)
        .bind(is_enabled)
        .execute(tx.conn())
        .await?;
        Ok(())
    }

    /// Increments the offboarding/role-change epoch and returns the new value (0 if no membership).
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn bump_authz_epoch(tx: &mut TenantTx<'_>, user_id: UserId) -> Result<i32, DbError> {
        let epoch: Option<i32> = sqlx::query_scalar(
            "UPDATE tenant_memberships \
             SET authz_epoch = authz_epoch + 1, updated_at = now() \
             WHERE tenant_id = $1 AND user_id = $2 \
             RETURNING authz_epoch",
        )
        .bind(tx.tenant_id().as_uuid())
        .bind(user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
        Ok(epoch.unwrap_or_default())
    }

    /// True only when `authorize` returns [`AuthzDecision::Allow`].
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn allowed(tx: &mut TenantTx<'_>, req: &AuthzRequest) -> Result<bool, DbError> {
        Ok(matches!(
            Self::authorize(tx, req).await?,
            AuthzDecision::Allow
        ))
    }

    /// Hydrates L1–L5 and delegates the decision to `agents_core::authz::evaluate`.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn authorize(
        tx: &mut TenantTx<'_>,
        req: &AuthzRequest,
    ) -> Result<AuthzDecision, DbError> {
        let tenant_id = tx.tenant_id().as_uuid();

        // L1 platform gate — absent setting means enabled.
        let platform_enabled: bool = sqlx::query_scalar(
            "SELECT COALESCE((SELECT is_enabled FROM platform_settings WHERE feature_key = $1), true)",
        )
        .bind(&req.feature_key)
        .fetch_one(tx.conn())
        .await?;

        // L2 tenant gate — absent setting means enabled.
        let tenant_enabled: bool = sqlx::query_scalar(
            "SELECT COALESCE((SELECT is_enabled FROM tenant_features \
              WHERE tenant_id = $1 AND feature_key = $2), true)",
        )
        .bind(tenant_id)
        .bind(&req.feature_key)
        .fetch_one(tx.conn())
        .await?;

        // L3/L4: tenant-wide assignments or assignments on an ancestor of the target unit.
        let role_permissions: Vec<(Vec<String>,)> = sqlx::query_as(
            "SELECT r.permissions \
             FROM role_assignments ra \
             JOIN org_roles r ON r.tenant_id = ra.tenant_id AND r.id = ra.role_id \
             WHERE ra.tenant_id = $1 AND ra.user_id = $2 \
               AND (ra.org_unit_id IS NULL OR EXISTS ( \
                 SELECT 1 FROM org_unit_closure c \
                 WHERE c.tenant_id = $1 \
                   AND c.ancestor_id = ra.org_unit_id \
                   AND c.descendant_id = $3))",
        )
        .bind(tenant_id)
        .bind(req.user_id.as_uuid())
        .bind(req.target_org_unit_id)
        .fetch_all(tx.conn())
        .await?;

        // An empty set means no in-scope assignment, so the L4 scope gate fails.
        let scope_matches = !role_permissions.is_empty();
        let view_permission = format!("{}.view", req.resource_kind);
        let role_allows_view = role_permissions.iter().any(|(permissions,)| {
            permissions.iter().any(|permission| {
                let permission = permission.as_str();
                permission == "*"
                    || permission == "view"
                    || permission == view_permission
                    || (req.required_level == AccessLevel::View && permission == req.permission)
            })
        });
        let role_allows_action = role_permissions.iter().any(|(permissions,)| {
            permissions.iter().any(|permission| {
                let permission = permission.as_str();
                permission == "*" || permission == req.permission
            })
        });

        // L5: user grant, any of the user's units/ancestors, or tenant-wide.
        let user_units = OrgUnitStore::user_org_unit_ancestors(tx, req.user_id).await?;
        let grant_levels: Vec<(String,)> = sqlx::query_as(
            "SELECT access_level FROM resource_grants \
             WHERE tenant_id = $1 AND resource_kind = $2 AND resource_id = $3 \
               AND ((principal_kind = 'user' AND principal_id = $4) \
                    OR (principal_kind = 'tenant' AND principal_id = tenant_id) \
                    OR (principal_kind = 'org_unit' AND principal_id = ANY($5)))",
        )
        .bind(tenant_id)
        .bind(&req.resource_kind)
        .bind(req.resource_id)
        .bind(req.user_id.as_uuid())
        .bind(user_units)
        .fetch_all(tx.conn())
        .await?;
        let resource_grant_allows_view = !grant_levels.is_empty();
        let resource_grant_allows_action = grant_levels.iter().any(|(level,)| {
            matches!(
                (req.required_level, level.as_str()),
                (AccessLevel::View, "view" | "edit" | "admin")
                    | (AccessLevel::Edit, "edit" | "admin")
                    | (AccessLevel::Admin, "admin")
            )
        });

        Ok(evaluate(LayerGates {
            platform_enabled,
            tenant_enabled,
            role_allows_view,
            role_allows_action,
            scope_matches,
            resource_grant_allows_view,
            resource_grant_allows_action,
        }))
    }

    /// Convenience check for background workers that only need the final allow/deny decision.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn authorize_allowed(
        tx: &mut TenantTx<'_>,
        req: &AuthzRequest,
    ) -> Result<bool, DbError> {
        Ok(matches!(
            Self::authorize(tx, req).await?,
            AuthzDecision::Allow
        ))
    }

    /// Effective features (platform ∩ tenant) and distinct role permissions for one user.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn compute_capabilities(
        tx: &mut TenantTx<'_>,
        user_id: UserId,
    ) -> Result<CapabilitiesResponse, DbError> {
        let tenant_id = tx.tenant_id().as_uuid();
        let authz_epoch: i32 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT authz_epoch FROM tenant_memberships \
              WHERE tenant_id = $1 AND user_id = $2), 0)",
        )
        .bind(tenant_id)
        .bind(user_id.as_uuid())
        .fetch_one(tx.conn())
        .await?;

        let mut features: BTreeMap<String, bool> = BTreeMap::new();
        let platform: Vec<(String, bool)> =
            sqlx::query_as("SELECT feature_key, is_enabled FROM platform_settings")
                .fetch_all(tx.conn())
                .await?;
        for (key, enabled) in platform {
            features.insert(key, enabled);
        }
        let tenant: Vec<(String, bool)> = sqlx::query_as(
            "SELECT feature_key, is_enabled FROM tenant_features WHERE tenant_id = $1",
        )
        .bind(tenant_id)
        .fetch_all(tx.conn())
        .await?;
        for (key, enabled) in tenant {
            features
                .entry(key)
                .and_modify(|value| *value = *value && enabled)
                .or_insert(enabled);
        }

        let assigned: Vec<(Vec<String>,)> = sqlx::query_as(
            "SELECT r.permissions \
             FROM role_assignments ra \
             JOIN org_roles r ON r.tenant_id = ra.tenant_id AND r.id = ra.role_id \
             WHERE ra.tenant_id = $1 AND ra.user_id = $2",
        )
        .bind(tenant_id)
        .bind(user_id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
        let permissions: Vec<String> = assigned
            .into_iter()
            .flat_map(|(permissions,)| permissions)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        Ok(CapabilitiesResponse {
            tenant_id: TenantId::from_uuid(tenant_id),
            user_id,
            authz_epoch,
            features,
            permissions,
        })
    }
}
