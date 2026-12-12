//! Unified five-layer RBAC access evaluation for Projects and all child resources.
//!
//! Ensures directory listing, detail retrieval, mutations, chat grounding, file/KB context,
//! and memory operations always agree on who holds `View`, `Edit`, or `Admin` access.

use agents_core::authz::AuthzDecision;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use uuid::Uuid;

use super::common::internal;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProjectAccess {
    pub owner_user_id: Uuid,
    pub can_view: bool,
    pub can_edit: bool,
    pub can_manage_access: bool,
}

/// Checks L1 (`platform_settings`) and L2 (`tenant_features`) gates for `"projects"`.
pub(crate) async fn projects_feature_enabled(tx: &mut TenantTx<'_>) -> Result<bool, ApiError> {
    let platform_enabled: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT is_enabled FROM platform_settings WHERE feature_key = 'projects'), true)",
    )
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if !platform_enabled {
        return Ok(false);
    }
    let tenant_enabled: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT is_enabled FROM tenant_features \
          WHERE tenant_id = $1 AND feature_key = 'projects'), true)",
    )
    .bind(tx.tenant_id().as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(tenant_enabled)
}

fn project_authz_req(
    user_id: UserId,
    project_id: Uuid,
    org_unit_id: Option<Uuid>,
    permission: &str,
    level: AccessLevel,
) -> AuthzRequest {
    AuthzRequest {
        user_id,
        feature_key: "projects".to_owned(),
        permission: format!("project.{permission}"),
        resource_kind: "project".to_owned(),
        resource_id: project_id,
        required_level: level,
        target_org_unit_id: org_unit_id,
    }
}

/// Evaluates effective project capabilities (`View`, `Edit`, `Admin`) for `user_id`.
/// Returns `Ok(None)` when the project is missing, soft-deleted, feature-disabled, or invisible.
pub(crate) async fn evaluate_project_access(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    project_id: Uuid,
) -> Result<Option<ProjectAccess>, ApiError> {
    if !projects_feature_enabled(tx).await? {
        return Ok(None);
    }
    let meta: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT owner_user_id, org_unit_id FROM projects WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(project_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some((owner_user_id, org_unit_id)) = meta else {
        return Ok(None);
    };
    if owner_user_id == user_id.as_uuid() {
        return Ok(Some(ProjectAccess {
            owner_user_id,
            can_view: true,
            can_edit: true,
            can_manage_access: true,
        }));
    }
    let tenant_uuid = tx.tenant_id().as_uuid();
    let has_role_assignments: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM role_assignments WHERE tenant_id = $1 AND user_id = $2)",
    )
    .bind(tenant_uuid)
    .bind(user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;

    if has_role_assignments {
        let can_view = matches!(
            RbacStore::authorize(
                tx,
                &project_authz_req(user_id, project_id, org_unit_id, "view", AccessLevel::View),
            )
            .await
            .map_err(|_| internal())?,
            AuthzDecision::Allow
        );
        if !can_view {
            return Ok(None);
        }
        let can_edit = matches!(
            RbacStore::authorize(
                tx,
                &project_authz_req(user_id, project_id, org_unit_id, "edit", AccessLevel::Edit),
            )
            .await
            .map_err(|_| internal())?,
            AuthzDecision::Allow
        );
        let can_manage_access = matches!(
            RbacStore::authorize(
                tx,
                &project_authz_req(
                    user_id,
                    project_id,
                    org_unit_id,
                    "admin",
                    AccessLevel::Admin
                ),
            )
            .await
            .map_err(|_| internal())?,
            AuthzDecision::Allow
        );
        return Ok(Some(ProjectAccess {
            owner_user_id,
            can_view,
            can_edit,
            can_manage_access,
        }));
    }

    // Standard workspace member without explicit custom org_roles: enforce L1/L2 (above),
    // active tenant membership, and L5 resource_grants (user / org_unit ancestor / tenant).
    let active_member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM tenant_memberships \
          WHERE tenant_id = $1 AND user_id = $2 AND status = 'active')",
    )
    .bind(tenant_uuid)
    .bind(user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    if !active_member {
        return Ok(None);
    }
    let user_units = OrgUnitStore::user_org_unit_ancestors(tx, user_id)
        .await
        .map_err(|_| internal())?;
    let levels: Vec<String> = sqlx::query_scalar(
        "SELECT access_level FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'project' AND resource_id = $2 \
           AND ((principal_kind = 'user' AND principal_id = $3) \
                OR (principal_kind = 'tenant' AND principal_id = tenant_id) \
                OR (principal_kind = 'org_unit' AND principal_id = ANY($4)))",
    )
    .bind(tenant_uuid)
    .bind(project_id)
    .bind(user_id.as_uuid())
    .bind(user_units)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if levels.is_empty() {
        return Ok(None);
    }
    let can_edit = levels
        .iter()
        .any(|l| matches!(l.as_str(), "edit" | "admin"));
    let can_manage_access = levels.iter().any(|l| l == "admin");
    Ok(Some(ProjectAccess {
        owner_user_id,
        can_view: true,
        can_edit,
        can_manage_access,
    }))
}

/// Requires at least `required` access on `project_id`; returns `NotFound` when hidden or denied.
pub(crate) async fn require_project_access(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    project_id: Uuid,
    required: AccessLevel,
) -> Result<ProjectAccess, ApiError> {
    let Some(access) = evaluate_project_access(tx, user_id, project_id).await? else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let ok = match required {
        AccessLevel::View => access.can_view,
        AccessLevel::Edit => access.can_edit,
        AccessLevel::Admin => access.can_manage_access,
    };
    if !ok {
        return Err(ApiError::new(if access.can_view {
            ErrorCode::PermissionDenied
        } else {
            ErrorCode::NotFound
        }));
    }
    Ok(access)
}

/// Returns candidate project IDs visible via ownership or direct/org-unit/tenant resource grants.
/// Callers must pair non-owner candidates with `evaluate_project_access` to enforce L1–L4 gates.
pub(crate) async fn user_org_unit_ids(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
) -> Result<Vec<Uuid>, ApiError> {
    OrgUnitStore::user_org_unit_ancestors(tx, user_id)
        .await
        .map_err(|_| internal())
}

/// Computes a human-readable visibility summary (`private`, `shared`, `workspace`) for UI badges.
pub(crate) async fn project_visibility_summary(
    tx: &mut TenantTx<'_>,
    project_id: Uuid,
    owner_user_id: Uuid,
) -> Result<String, ApiError> {
    let rows: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT principal_kind, principal_id FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'project' AND resource_id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(project_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    if rows
        .iter()
        .any(|(k, pid)| k == "tenant" && *pid == tx.tenant_id().as_uuid())
    {
        return Ok("workspace".to_owned());
    }
    let has_other = rows
        .iter()
        .any(|(k, pid)| k == "org_unit" || (k == "user" && *pid != owner_user_id));
    Ok(if has_other { "shared" } else { "private" }.to_owned())
}
