//! Durable Prism version checks: claim queued `pending` versions and stale `checking` versions,
//! run the same validation and one-repair pass as a turn, and record the outcome.

use std::time::Duration;

use agents_auth::sessions::{ActorRef, Principal};
use agents_db::ai_policy::{AiPolicyStore, TenantAiPolicy};
use agents_kernel::{ApiError, ErrorCode, TenantId, UserId};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::prism_repair::attempt_repair;
use super::prism_validate::{
    CheckInput, OccurrenceKey, PendingPrismCheck, finish_validation, load_check_input,
    validate_body,
};
use crate::AppState;
use crate::routes_workspace::chat_guard::compiled_policy;

/// Newly queued AI versions get a short grace period so the post-commit task claims them first.
const PENDING_GRACE_SECONDS: f64 = 1.0;
/// A `checking` row older than this belongs to a crashed worker and may be reclaimed.
const CHECKING_STALE_MINUTES: i32 = 10;
/// The post-commit task checks new versions at once; this loop only recovers what a restart or
/// crash left behind, and each pass opens a transaction per tenant, so it need not hurry.
const IDLE_POLL: Duration = Duration::from_secs(2);

struct ClaimedCheck {
    tenant_id: TenantId,
    owner_user_id: UserId,
    prism_id: Uuid,
    version: i32,
    occurrence: Option<OccurrenceKey>,
    input: CheckInput,
    policy: TenantAiPolicy,
}

pub(crate) async fn wait_for_gate(state: &AppState) {
    if let Some(gate) = state.prism_check_gate.clone()
        && let Ok(permit) = gate.acquire().await
    {
        drop(permit);
    }
}

async fn claim_next_in_tenant(
    state: &AppState,
    tenant_uuid: Uuid,
) -> Result<Option<ClaimedCheck>, ApiError> {
    let Some(pool) = state.db.as_ref() else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    let tenant_id = TenantId::from_uuid(tenant_uuid);
    let mut tx = pool
        .begin_tenant(tenant_id, None)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let claimed: Option<(Uuid, i32)> = sqlx::query_as(
        "WITH candidate AS ( \
           SELECT v.prism_id, v.version FROM prism_versions v \
           JOIN prisms p ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
             AND p.deleted_at IS NULL \
           WHERE v.tenant_id = $1 \
             AND ((v.validation_status = 'pending' \
                   AND v.created_at <= now() - make_interval(secs => $2)) \
                  OR (v.validation_status = 'checking' \
                      AND COALESCE(v.validation_checked_at, v.created_at) \
                          < now() - make_interval(mins => $3))) \
           ORDER BY v.created_at ASC, v.version ASC \
           FOR UPDATE OF v SKIP LOCKED \
           LIMIT 1 \
         ) \
         UPDATE prism_versions v \
         SET validation_status = 'checking', validation_checked_at = now() \
         FROM candidate c \
         WHERE v.tenant_id = $1 AND v.prism_id = c.prism_id AND v.version = c.version \
         RETURNING v.prism_id, v.version",
    )
    .bind(tenant_id.as_uuid())
    .bind(PENDING_GRACE_SECONDS)
    .bind(CHECKING_STALE_MINUTES)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some((prism_id, version)) = claimed else {
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    };
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_user_id FROM prisms \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant_id.as_uuid())
    .bind(prism_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let input = load_check_input(&mut tx, tenant_id.as_uuid(), prism_id, version).await?;
    let occurrence: Option<(Uuid, String, i32)> = sqlx::query_as(
        "SELECT chat_id, message_id, ordinal FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 AND outcome = 'saved' \
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(tenant_id.as_uuid())
    .bind(prism_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let policy = AiPolicyStore::get(&mut tx)
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let (Some(owner_user_id), Some(input)) = (owner, input) else {
        tx.rollback()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        return Ok(None);
    };
    tx.commit()
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    Ok(Some(ClaimedCheck {
        tenant_id,
        owner_user_id: UserId::from_uuid(owner_user_id),
        prism_id,
        version,
        occurrence: occurrence.map(|(chat_id, message_id, ordinal)| OccurrenceKey {
            chat_id,
            message_id,
            ordinal,
        }),
        input,
        policy,
    }))
}

async fn run_claimed(state: &AppState, claimed: ClaimedCheck) -> Result<(), ApiError> {
    let principal = Principal::background(ActorRef::new(claimed.tenant_id, claimed.owner_user_id));
    let checked = validate_body(
        state,
        &claimed.input.kind,
        &claimed.input.title,
        &claimed.input.body,
        claimed.input.design_snapshot.as_ref(),
    )
    .await;
    finish_validation(
        state,
        &principal,
        claimed.prism_id,
        claimed.version,
        &checked,
        claimed.occurrence.as_ref(),
    )
    .await?;
    if checked.status == "invalid"
        && let Some(occurrence) = claimed.occurrence
    {
        let Ok(policy) = compiled_policy(state, claimed.tenant_id, &claimed.policy) else {
            return Ok(());
        };
        let check = PendingPrismCheck {
            chat_id: occurrence.chat_id,
            message_id: occurrence.message_id,
            ordinal: occurrence.ordinal,
            prism_id: claimed.prism_id,
            version: claimed.version,
        };
        attempt_repair(state, &principal, &check, &checked.diagnostics, &policy).await;
    }
    Ok(())
}

async fn process_next_inner(
    state: &AppState,
    tenant_filter: Option<TenantId>,
) -> Result<bool, ApiError> {
    let Some(pool) = state.db.as_ref() else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    let tenant_ids: Vec<Uuid> = match tenant_filter {
        Some(tenant) => vec![tenant.as_uuid()],
        None => sqlx::query_scalar("SELECT id FROM tenants ORDER BY id")
            .fetch_all(pool.raw_pool())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?,
    };
    for tenant_uuid in tenant_ids {
        if let Some(claimed) = claim_next_in_tenant(state, tenant_uuid).await? {
            run_claimed(state, claimed).await?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Claims and runs at most one queued or stale version check. The deterministic test hook.
pub async fn run_next_prism_check(
    state: &AppState,
    tenant_filter: Option<TenantId>,
) -> Result<bool, ApiError> {
    wait_for_gate(state).await;
    process_next_inner(state, tenant_filter).await
}

/// Runs the durable checker periodically until `token` is cancelled.
pub async fn run_worker_loop_for(
    state: AppState,
    tenant_filter: Option<TenantId>,
    token: CancellationToken,
) {
    wait_for_gate(&state).await;
    while !token.is_cancelled() {
        match process_next_inner(&state, tenant_filter).await {
            Ok(true) => continue,
            Ok(false) => {}
            Err(_) => {
                tracing::warn!("prism check worker pass failed");
            }
        }
        tokio::select! {
            () = token.cancelled() => break,
            () = tokio::time::sleep(IDLE_POLL) => {}
        }
    }
}

/// Production worker loop across every tenant, started with the server.
pub async fn run_worker(state: AppState, token: CancellationToken) {
    run_worker_loop_for(state, None, token).await;
}
