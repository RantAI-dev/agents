//! Narrow helpers shared by the P2-C vertical routes.

use agents_auth::sessions::{ActorRef, Principal};
use agents_core::authz::AuthzDecision;
use agents_db::TenantTx;
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_kernel::{ApiError, ErrorCode, UserId};
use agents_worker::files::enqueue_object_deletion;
use axum::http::{HeaderMap, Method, Uri};
use uuid::Uuid;

use crate::AppState;

pub(crate) async fn authenticate(
    state: &AppState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Result<Principal, ApiError> {
    crate::routes::authenticate(state, method, uri, headers).await
}

pub(crate) async fn tenant_tx<'a>(
    state: &'a AppState,
    principal: &Principal,
) -> Result<TenantTx<'a>, ApiError> {
    tenant_tx_for_actor(state, &principal.actor()).await
}

/// Opens a tenant transaction for a background actor (a claimed job's tenant + user). The job
/// handler re-checks membership and authorization inside it before doing any work.
pub(crate) async fn tenant_tx_for_actor<'a>(
    state: &'a AppState,
    actor: &ActorRef,
) -> Result<TenantTx<'a>, ApiError> {
    let Some(pool) = &state.db else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    pool.begin_tenant(actor.tenant_id, Some(actor.user_id))
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

/// Authorizes one L5 request. `deny_code` is the caller's chosen code for both deny outcomes, so
/// resource routes can fail with 404 without leaking existence while admin routes use 403.
pub(crate) async fn authorize(
    tx: &mut TenantTx<'_>,
    req: &AuthzRequest,
    deny_code: ErrorCode,
) -> Result<(), ApiError> {
    match RbacStore::authorize(tx, req).await {
        Ok(AuthzDecision::Allow) => Ok(()),
        Ok(AuthzDecision::DenyForbidden | AuthzDecision::DenyNotFound) => {
            Err(ApiError::new(deny_code))
        }
        Err(_) => Err(ApiError::new(ErrorCode::Internal)),
    }
}

/// For agent writes that answer with the agent's content. Editing and viewing are separate
/// permissions, so a role may hold edit alone; such a write would hand it what it may not read.
pub(crate) async fn authorize_agent_write(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    agent_id: Uuid,
) -> Result<(), ApiError> {
    for (action, level) in [("view", AccessLevel::View), ("edit", AccessLevel::Edit)] {
        let req = resource_request(user_id, "agents", "agent", agent_id, action, level);
        authorize(tx, &req, ErrorCode::NotFound).await?;
    }
    Ok(())
}

/// Whether the caller may read what an agent's editors have not published yet.
pub(crate) async fn may_read_agent_draft(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    agent_id: Uuid,
) -> Result<bool, ApiError> {
    let req = resource_request(
        user_id,
        "agents",
        "agent",
        agent_id,
        "edit",
        AccessLevel::Edit,
    );
    match authorize(tx, &req, ErrorCode::NotFound).await {
        Ok(()) => Ok(true),
        Err(err) if err.code == ErrorCode::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// For agent reads. An agent that was never published is all draft, so to anyone who cannot edit
/// it or made it, it does not exist.
pub(crate) async fn authorize_agent_view(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    agent_id: Uuid,
) -> Result<(), ApiError> {
    let req = resource_request(
        user_id,
        "agents",
        "agent",
        agent_id,
        "view",
        AccessLevel::View,
    );
    authorize(tx, &req, ErrorCode::NotFound).await?;
    let published: Option<bool> = sqlx::query_scalar(
        "SELECT published_version_id IS NOT NULL OR owner_user_id = $2 FROM agents \
         WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(agent_id)
    .bind(user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    match published {
        Some(true) => Ok(()),
        Some(false) if may_read_agent_draft(tx, user_id, agent_id).await? => Ok(()),
        _ => Err(ApiError::new(ErrorCode::NotFound)),
    }
}

/// The version the gallery and share surfaces show: newest not-invalid (or saved by a person),
/// falling back to the newest overall. `None` when the Prism is gone or has no versions.
pub(crate) async fn prism_current_version(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    prism_id: Uuid,
) -> Result<Option<i32>, ApiError> {
    let row: Option<Option<i32>> = sqlx::query_scalar(
        "SELECT prism_current_version(tenant_id, id) FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(row.flatten())
}

pub(crate) async fn prism_version_exists(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3)",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))
}

/// Decodes lowercase or uppercase hex into raw bytes for `BYTEA` bind parameters.
pub(crate) fn hex_to_bytes(value: &str) -> Vec<u8> {
    let src = value.as_bytes();
    let mut out = Vec::with_capacity(src.len() / 2);
    let mut offset = 0usize;
    while let (Some(hi_byte), Some(lo_byte)) = (src.get(offset), src.get(offset + 1)) {
        let Some(hi) = hex_nibble(*hi_byte) else {
            break;
        };
        let Some(lo) = hex_nibble(*lo_byte) else {
            break;
        };
        out.push((hi << 4) | lo);
        offset += 2;
    }
    out
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn resource_request(
    user_id: agents_kernel::UserId,
    feature_key: &str,
    resource_kind: &str,
    resource_id: uuid::Uuid,
    action: &str,
    required_level: agents_db::rbac::AccessLevel,
) -> AuthzRequest {
    AuthzRequest {
        user_id,
        feature_key: feature_key.to_owned(),
        permission: format!("{resource_kind}.{action}"),
        resource_kind: resource_kind.to_owned(),
        resource_id,
        required_level,
        target_org_unit_id: None,
    }
}

/// A visible Prism that the caller may edit. A visible caller without edit receives 403; an
/// invisible one receives 404 so tenancy is never leaked.
pub(crate) async fn require_prism_edit(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
    prism_id: Uuid,
) -> Result<(), ApiError> {
    authorize(
        tx,
        &resource_request(
            user_id,
            "prisms",
            "prism",
            prism_id,
            "view",
            AccessLevel::View,
        ),
        ErrorCode::NotFound,
    )
    .await?;
    let decision = RbacStore::authorize(
        tx,
        &resource_request(
            user_id,
            "prisms",
            "prism",
            prism_id,
            "edit",
            AccessLevel::Edit,
        ),
    )
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if matches!(decision, AuthzDecision::Allow) {
        Ok(())
    } else {
        Err(ApiError::new(ErrorCode::PermissionDenied))
    }
}

/// Removes an uploaded object no row names. Only a row's own deletion queues its key by itself, so
/// when the store refuses, the key is queued here for the sweeper.
pub(crate) async fn discard_object(state: &AppState, principal: &Principal, key: &str) {
    if state.storage.delete(key).await.is_ok() {
        return;
    }
    let queued = async {
        let mut tx = tenant_tx(state, principal).await.map_err(|_| "tx")?;
        enqueue_object_deletion(&mut tx, key)
            .await
            .map_err(|_| "insert")?;
        tx.commit().await.map_err(|_| "commit")
    }
    .await;
    if let Err(step) = queued {
        tracing::error!(error = step, "an unused object was not queued for deletion");
    }
}

/// Stores the object with no transaction open: a slow store must not hold a row lock or a pooled
/// connection. A failed put may still have landed, so its key is cleared too.
pub(crate) async fn put_object(
    state: &AppState,
    principal: &Principal,
    key: &str,
    bytes: &[u8],
    mime_type: &str,
) -> Result<(), ApiError> {
    if let Err(err) = state.storage.put(key, bytes, mime_type).await {
        discard_object(state, principal, key).await;
        return Err(err);
    }
    Ok(())
}
