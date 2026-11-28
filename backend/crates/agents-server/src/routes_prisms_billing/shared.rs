//! Narrow helpers shared by the P2-C vertical routes.

use agents_auth::sessions::Principal;
use agents_core::authz::AuthzDecision;
use agents_db::rbac::{AuthzRequest, RbacStore};
use agents_db::{DbPool, TenantTx};
use agents_kernel::{ApiError, ErrorCode, TenantId, UserId};
use axum::http::{HeaderMap, Method, Uri};
use tokio::sync::OnceCell;

use crate::AppState;

/// `rantai_maintenance` is the only role allowed to touch the append-only payment tables and the
/// public-link table. One lazy pool per process; never used for tenant-scoped RLS reads.
static MAINTENANCE_POOL: OnceCell<DbPool> = OnceCell::const_new();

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
    let Some(pool) = &state.db else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    pool.begin_tenant(principal.tenant_id, Some(principal.user_id))
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

pub(crate) async fn tenant_tx_for(
    pool: &DbPool,
    tenant_id: TenantId,
    user_id: Option<UserId>,
) -> Result<TenantTx<'_>, ApiError> {
    pool.begin_tenant(tenant_id, user_id)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))
}

pub(crate) async fn maintenance_pool() -> Result<&'static DbPool, ApiError> {
    MAINTENANCE_POOL
        .get_or_try_init(|| async {
            let url = std::env::var("MAINTENANCE_DATABASE_URL")
                .map_err(|_| ApiError::new(ErrorCode::Unavailable))?;
            DbPool::connect(&url, 4)
                .await
                .map_err(|_| ApiError::new(ErrorCode::Unavailable))
        })
        .await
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
