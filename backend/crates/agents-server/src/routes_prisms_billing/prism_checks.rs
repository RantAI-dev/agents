//! Durable Prism version checks: claim queued `pending` versions and stale `checking` versions,
//! run the same validation and one-repair pass as a turn, and record the outcome.

use std::time::Duration;

use agents_auth::sessions::{ActorRef, Principal};
use agents_db::ai_policy::{AiPolicyStore, TenantAiPolicy};
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, TenantId, UserId};
use chrono::{DateTime, Utc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::prism_repair::attempt_repair;
use super::prism_save_helpers::is_active_tenant_member;
use super::prism_validate::{
    CheckInput, OccurrenceKey, PendingPrismCheck, finish_validation, load_check_input,
    parse_diagnostics,
};
use super::shared::{authorize, resource_request};
use crate::AppState;
use crate::routes_workspace::chat_guard::compiled_policy;

/// Newly queued AI versions get a short grace period so the post-commit task claims them first.
const PENDING_GRACE_SECONDS: f64 = 1.0;
/// A `checking` row older than this belongs to a crashed worker and may be reclaimed.
const CHECKING_STALE_MINUTES: i32 = 10;
/// A `repairing` occurrence older than this belongs to a crashed worker and may be reclaimed.
const REPAIR_STALE_MINUTES: i32 = 15;
/// The post-commit task checks new versions at once; this loop only recovers what a restart or
/// crash left behind, and each pass opens a transaction per tenant, so it need not hurry.
const IDLE_POLL: Duration = Duration::from_secs(2);

struct ClaimedCheck {
    tenant_id: TenantId,
    owner_user_id: UserId,
    repair_user_id: UserId,
    prism_id: Uuid,
    version: i32,
    claimed_at: DateTime<Utc>,
    occurrence: Option<OccurrenceKey>,
    input: CheckInput,
    policy: TenantAiPolicy,
}

struct StrandedRepair {
    tenant_id: TenantId,
    actor_user_id: UserId,
    check: PendingPrismCheck,
    diagnostics: Vec<String>,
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
    let claimed: Option<(Uuid, i32, Option<DateTime<Utc>>)> = sqlx::query_as(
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
         RETURNING v.prism_id, v.version, v.validation_checked_at",
    )
    .bind(tenant_id.as_uuid())
    .bind(PENDING_GRACE_SECONDS)
    .bind(CHECKING_STALE_MINUTES)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some((prism_id, version, Some(claimed_at))) = claimed else {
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
    let occurrence: Option<(Uuid, String, i32, Option<Uuid>)> = sqlx::query_as(
        "SELECT chat_id, message_id, ordinal, actor_user_id FROM chat_prism_occurrences \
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
    let repair_user_id = occurrence
        .as_ref()
        .and_then(|(_, _, _, actor)| *actor)
        .unwrap_or(owner_user_id);
    Ok(Some(ClaimedCheck {
        tenant_id,
        owner_user_id: UserId::from_uuid(owner_user_id),
        repair_user_id: UserId::from_uuid(repair_user_id),
        prism_id,
        version,
        claimed_at,
        occurrence: occurrence.map(|(chat_id, message_id, ordinal, _)| OccurrenceKey {
            chat_id,
            message_id,
            ordinal,
        }),
        input,
        policy,
    }))
}

/// Finds an eligible `invalid` AI version whose occurrence never had repair claimed (e.g. a
/// crash right after `finish_validation(invalid)`) or whose repair claim went stale.
/// Paginates by `(checked_at, prism_id, version, chat_id, message_id, ordinal)` so ineligible
/// rows (including >25 tied occurrences on the same invalid version) can never starve eligible
/// repairs behind them.
async fn find_stranded_repair_in_tenant(
    state: &AppState,
    tenant_uuid: Uuid,
) -> Result<Option<StrandedRepair>, ApiError> {
    const PAGE_SIZE: i64 = 25;
    struct StrandedCursor {
        sort_ts: DateTime<Utc>,
        prism_id: Uuid,
        version: i32,
        chat_id: Uuid,
        message_id: String,
        ordinal: i32,
    }
    let Some(pool) = state.db.as_ref() else {
        return Err(ApiError::new(ErrorCode::Unavailable));
    };
    let tenant_id = TenantId::from_uuid(tenant_uuid);
    type StrandedRow = (
        Uuid,
        Uuid,
        String,
        i32,
        Uuid,
        i32,
        Option<String>,
        DateTime<Utc>,
    );
    let mut cursor: Option<StrandedCursor> = None;
    let mut cached_policy: Option<TenantAiPolicy> = None;

    loop {
        let mut tx = pool
            .begin_tenant(tenant_id, None)
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let candidates: Vec<StrandedRow> = sqlx::query_as(
            "SELECT COALESCE(o.actor_user_id, p.owner_user_id), o.chat_id, o.message_id, \
                    o.ordinal, v.prism_id, v.version, v.validation_diagnostics, \
                    COALESCE(v.validation_checked_at, v.created_at) AS sort_ts \
             FROM prism_versions v \
             JOIN prisms p \
               ON p.tenant_id = v.tenant_id AND p.id = v.prism_id \
              AND p.deleted_at IS NULL AND p.latest_version = v.version \
             JOIN chat_prism_occurrences o \
               ON o.tenant_id = v.tenant_id AND o.prism_id = v.prism_id \
              AND o.version = v.version AND o.outcome = 'saved' \
             WHERE v.tenant_id = $1 \
               AND v.origin = 'ai' \
               AND v.validation_status = 'invalid' \
               AND o.message_id ~ '^[0-9a-fA-F-]{36}$' \
               AND ( \
                 (o.repair_status IS NULL \
                  AND COALESCE(v.validation_checked_at, v.created_at) \
                      <= now() - make_interval(secs => $2)) \
                 OR (o.repair_status = 'repairing' \
                     AND o.repair_claimed_at < now() - make_interval(mins => $3)) \
               ) \
               AND ( \
                 $4::timestamptz IS NULL \
                 OR (COALESCE(v.validation_checked_at, v.created_at), v.prism_id, v.version, \
                     o.chat_id, o.message_id, o.ordinal) \
                    > ($4::timestamptz, $5::uuid, $6::int, $7::uuid, $8::text, $9::int) \
               ) \
             ORDER BY COALESCE(v.validation_checked_at, v.created_at) ASC, v.prism_id ASC, \
                      v.version ASC, o.chat_id ASC, o.message_id ASC, o.ordinal ASC \
             LIMIT $10",
        )
        .bind(tenant_id.as_uuid())
        .bind(PENDING_GRACE_SECONDS)
        .bind(REPAIR_STALE_MINUTES)
        .bind(cursor.as_ref().map(|c| c.sort_ts))
        .bind(cursor.as_ref().map(|c| c.prism_id))
        .bind(cursor.as_ref().map(|c| c.version))
        .bind(cursor.as_ref().map(|c| c.chat_id))
        .bind(cursor.as_ref().map(|c| c.message_id.as_str()))
        .bind(cursor.as_ref().map(|c| c.ordinal))
        .bind(PAGE_SIZE)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if !candidates.is_empty() && cached_policy.is_none() {
            cached_policy = Some(
                AiPolicyStore::get(&mut tx)
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::Internal))?,
            );
        }
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if candidates.is_empty() {
            return Ok(None);
        }
        let page_len = candidates.len();
        let Some(policy) = cached_policy.clone() else {
            return Ok(None);
        };
        // `chat_sessions` and `chat_messages` are RLS-scoped to `app_user_id()`, so verify both
        // Prism edit permission and message eligibility under the originating chat actor's scope.
        for (
            actor_user_id,
            chat_id,
            message_id,
            ordinal,
            prism_id,
            version,
            diagnostics,
            sort_ts,
        ) in candidates
        {
            cursor = Some(StrandedCursor {
                sort_ts,
                prism_id,
                version,
                chat_id,
                message_id: message_id.clone(),
                ordinal,
            });
            let actor = UserId::from_uuid(actor_user_id);
            let mut user_tx = pool
                .begin_tenant(tenant_id, Some(actor))
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            let edit_req = resource_request(
                actor,
                "prisms",
                "prism",
                prism_id,
                "edit",
                AccessLevel::Edit,
            );
            let is_active = is_active_tenant_member(&mut user_tx, actor).await?;
            let can_edit = is_active
                && authorize(&mut user_tx, &edit_req, ErrorCode::NotFound)
                    .await
                    .is_ok();
            let eligible = if can_edit {
                sqlx::query_scalar(
                    "SELECT EXISTS( \
                       SELECT 1 FROM chat_sessions s \
                       JOIN chat_messages m \
                         ON m.tenant_id = s.tenant_id AND m.session_id = s.id AND m.id = $3::uuid \
                       WHERE s.tenant_id = $1 AND s.id = $2 \
                         AND s.is_incognito = false AND s.deleted_at IS NULL \
                         AND m.status = 'active' AND m.stopped IS NULL \
                         AND (m.finish_outcome IS NULL OR m.finish_outcome NOT IN ('failed', 'truncated')) \
                         AND NOT ($4 = ANY(COALESCE(m.prism_draft_ordinals, '{}'))) \
                     )",
                )
                .bind(tenant_id.as_uuid())
                .bind(chat_id)
                .bind(&message_id)
                .bind(ordinal)
                .fetch_one(user_tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?
            } else {
                false
            };
            user_tx
                .commit()
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
            if eligible {
                return Ok(Some(StrandedRepair {
                    tenant_id,
                    actor_user_id: actor,
                    check: PendingPrismCheck {
                        chat_id,
                        message_id,
                        ordinal,
                        prism_id,
                        version,
                    },
                    diagnostics: parse_diagnostics(diagnostics.as_deref()),
                    policy,
                }));
            }
        }
        if i64::try_from(page_len).unwrap_or(0) < PAGE_SIZE {
            return Ok(None);
        }
    }
}

async fn run_claimed(state: &AppState, claimed: ClaimedCheck) -> Result<(), ApiError> {
    let principal = Principal::background(ActorRef::new(claimed.tenant_id, claimed.owner_user_id));
    let checked = super::prism_validate::validate_body_with_assets(
        state,
        &claimed.input.kind,
        &claimed.input.title,
        &claimed.input.body,
        claimed.input.design_snapshot.as_ref(),
        Some(&claimed.input.asset_pins),
    )
    .await;
    let (applied, _) = finish_validation(
        state,
        &principal,
        claimed.prism_id,
        claimed.version,
        claimed.claimed_at,
        &checked,
        claimed.occurrence.as_ref(),
    )
    .await?;
    if !applied {
        // Another worker reclaimed this check while we were running; discard our lost result.
        return Ok(());
    }
    if checked.status == "invalid"
        && let Some(occurrence) = claimed.occurrence
    {
        let Ok(policy) = compiled_policy(state, claimed.tenant_id, &claimed.policy) else {
            return Ok(());
        };
        let repair_principal =
            Principal::background(ActorRef::new(claimed.tenant_id, claimed.repair_user_id));
        let check = PendingPrismCheck {
            chat_id: occurrence.chat_id,
            message_id: occurrence.message_id,
            ordinal: occurrence.ordinal,
            prism_id: claimed.prism_id,
            version: claimed.version,
        };
        attempt_repair(
            state,
            &repair_principal,
            &check,
            &checked.diagnostics,
            &policy,
        )
        .await;
    }
    Ok(())
}

async fn run_stranded_repair(state: &AppState, stranded: StrandedRepair) {
    let principal =
        Principal::background(ActorRef::new(stranded.tenant_id, stranded.actor_user_id));
    let Ok(policy) = compiled_policy(state, stranded.tenant_id, &stranded.policy) else {
        return;
    };
    attempt_repair(
        state,
        &principal,
        &stranded.check,
        &stranded.diagnostics,
        &policy,
    )
    .await;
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
        if let Some(stranded) = find_stranded_repair_in_tenant(state, tenant_uuid).await? {
            run_stranded_repair(state, stranded).await;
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
