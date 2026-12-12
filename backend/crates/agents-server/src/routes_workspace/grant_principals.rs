//! Who a resource grant may name, and what a share list may say about them.
//!
//! `users` carries no tenant and no row-level security, so a lookup by id alone reaches people of
//! other organizations. Every name and email on a share surface goes through active membership here.

use std::collections::HashMap;

use agents_db::TenantTx;
use agents_db::rbac::PrincipalKind;
use agents_kernel::{ApiError, ErrorCode};
use uuid::Uuid;

use super::common::internal;

const EVERYONE: &str = "Everyone in workspace";
const UNKNOWN_MEMBER: &str = "Workspace member";

#[derive(Debug, Clone)]
pub(crate) struct GrantPrincipal {
    pub id: Uuid,
    pub label: String,
    pub email: Option<String>,
}

impl GrantPrincipal {
    fn member(id: Uuid, name: String, email: String) -> Self {
        Self {
            id,
            label: if name.trim().is_empty() {
                email.clone()
            } else {
                name
            },
            email: Some(email),
        }
    }

    fn unknown_member(id: Uuid) -> Self {
        Self {
            id,
            label: UNKNOWN_MEMBER.to_owned(),
            email: None,
        }
    }
}

/// The active members of this tenant among `ids`. Anyone else is absent from the map.
pub(crate) async fn active_members(
    tx: &mut TenantTx<'_>,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, GrantPrincipal>, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT u.id, u.display_name, u.email FROM users u \
         JOIN tenant_memberships tm ON tm.user_id = u.id \
         WHERE tm.tenant_id = $1 AND tm.status = 'active' AND u.id = ANY($2)",
    )
    .bind(tenant)
    .bind(ids)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(rows
        .into_iter()
        .map(|(id, name, email)| (id, GrantPrincipal::member(id, name, email)))
        .collect())
}

/// The label of a stored grantee, or "Workspace member" for someone who is not (or no longer) here.
pub(crate) fn member_or_unknown(
    members: &HashMap<Uuid, GrantPrincipal>,
    id: Uuid,
) -> GrantPrincipal {
    members
        .get(&id)
        .cloned()
        .unwrap_or_else(|| GrantPrincipal::unknown_member(id))
}

/// The principal if it belongs to this tenant. `None` covers both "does not exist" and "belongs to
/// another organization", so a caller cannot tell the two apart.
pub(crate) async fn describe_principal(
    tx: &mut TenantTx<'_>,
    kind: PrincipalKind,
    id: Uuid,
) -> Result<Option<GrantPrincipal>, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let label: Option<String> = match kind {
        PrincipalKind::User => return Ok(active_members(tx, &[id]).await?.remove(&id)),
        PrincipalKind::OrgUnit => {
            sqlx::query_scalar("SELECT name FROM org_units WHERE id = $1 AND tenant_id = $2")
                .bind(id)
                .bind(tenant)
                .fetch_optional(tx.conn())
                .await
                .map_err(|_| internal())?
        }
        PrincipalKind::Tenant if id != tenant => None,
        PrincipalKind::Tenant => sqlx::query_scalar("SELECT name FROM tenants WHERE id = $1")
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?,
    };
    Ok(label.map(|label| GrantPrincipal {
        id,
        label,
        email: None,
    }))
}

/// Resolves the principal named in a share request, by id or (for a person) by email.
pub(crate) async fn resolve_grant_principal(
    tx: &mut TenantTx<'_>,
    kind: PrincipalKind,
    id: Option<Uuid>,
    email: Option<&str>,
) -> Result<GrantPrincipal, ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let email = email.map(str::trim).filter(|value| !value.is_empty());
    let found = match (kind, id, email) {
        (PrincipalKind::Tenant, named, _) => {
            named
                .is_none_or(|named| named == tenant)
                .then(|| GrantPrincipal {
                    id: tenant,
                    label: EVERYONE.to_owned(),
                    email: None,
                })
        }
        (_, Some(id), _) => describe_principal(tx, kind, id).await?,
        (PrincipalKind::User, None, Some(email)) => sqlx::query_as(
            "SELECT u.id, u.display_name, u.email FROM users u \
             JOIN tenant_memberships tm ON tm.user_id = u.id \
             WHERE tm.tenant_id = $1 AND tm.status = 'active' AND lower(u.email) = lower($2)",
        )
        .bind(tenant)
        .bind(email)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .map(|(id, name, email)| GrantPrincipal::member(id, name, email)),
        _ => return Err(ApiError::new(ErrorCode::InvalidRequest)),
    };
    found.ok_or_else(|| ApiError::new(ErrorCode::NotFound))
}

/// One row of a share list, owner included.
pub(crate) struct ListedGrant {
    pub kind: String,
    pub principal: GrantPrincipal,
    pub access_level: String,
    pub is_owner: bool,
}

/// The grants on one resource, people first, with the owner at the top when no row names them.
pub(crate) async fn list_resource_grants(
    tx: &mut TenantTx<'_>,
    resource_kind: &str,
    resource_id: Uuid,
    owner: Option<Uuid>,
) -> Result<Vec<ListedGrant>, ApiError> {
    let rows: Vec<(String, Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT g.principal_kind, g.principal_id, g.access_level, ou.name \
         FROM resource_grants g \
         LEFT JOIN org_units ou ON g.principal_kind = 'org_unit' \
           AND ou.tenant_id = g.tenant_id AND ou.id = g.principal_id \
         WHERE g.tenant_id = $1 AND g.resource_kind = $2 AND g.resource_id = $3 \
         ORDER BY CASE g.principal_kind WHEN 'user' THEN 0 WHEN 'org_unit' THEN 1 ELSE 2 END, \
                  g.created_at ASC",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(resource_kind)
    .bind(resource_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let tenant = tx.tenant_id().as_uuid();
    let people: Vec<Uuid> = rows
        .iter()
        .filter(|(kind, ..)| kind == "user")
        .map(|(_, id, ..)| *id)
        .chain(owner)
        .collect();
    let members = active_members(tx, &people).await?;

    let mut listed: Vec<ListedGrant> = rows
        .into_iter()
        .map(|(kind, id, access_level, unit_name)| {
            let principal = match kind.as_str() {
                "user" => member_or_unknown(&members, id),
                "org_unit" => GrantPrincipal {
                    id,
                    label: unit_name.unwrap_or_else(|| "Group".to_owned()),
                    email: None,
                },
                // A tenant grant that names another tenant gives nobody access.
                _ => GrantPrincipal {
                    id,
                    label: if id == tenant {
                        EVERYONE.to_owned()
                    } else {
                        id.to_string()
                    },
                    email: None,
                },
            };
            ListedGrant {
                is_owner: kind == "user" && Some(id) == owner,
                kind,
                principal,
                access_level,
            }
        })
        .collect();
    if let Some(owner) = owner
        && !listed.iter().any(|grant| grant.is_owner)
    {
        listed.insert(
            0,
            ListedGrant {
                kind: "user".to_owned(),
                principal: member_or_unknown(&members, owner),
                access_level: "admin".to_owned(),
                is_owner: true,
            },
        );
    }
    Ok(listed)
}
