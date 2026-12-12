//! The `chat_runs` row over a run's life: claimed when the question arrives, kept alive by a lease
//! while the turn runs, and ended exactly once.
//!
//! Cancelling is an update of this row and nothing else, so it works whichever server process runs
//! the turn, and Postgres decides whether a Stop or the natural end came first.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, RunId};
use uuid::Uuid;

use super::common::internal;
use super::decision::{MODE_AUTO, promote_to_auto};
use crate::AppState;
use crate::routes_prisms_billing::shared::tenant_tx;

/// How long a run may go without a sign of life before it counts as dead.
pub(crate) const LEASE_SECS: i32 = 30;
/// How long after its end a run may still be handing its last frames to the replay log.
const CLOSING_SECS: i32 = 15;

/// One run of one chat. A client may choose the run id, so the id alone does not name a run:
/// another person's run with the same id is a different run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct RunKey {
    pub session_id: Uuid,
    pub run_id: RunId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunStatus {
    Running,
    Completed,
    Cancelled,
    Failed,
}

impl RunStatus {
    fn parse(raw: &str) -> Self {
        match raw {
            "completed" => Self::Completed,
            "cancelled" => Self::Cancelled,
            "failed" => Self::Failed,
            _ => Self::Running,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }
}

/// Takes the run id for one question and records the run as `running`.
///
/// Returns `Cancelled` when Stop overtook the question: the id is claimed, and the turn starts
/// already stopped. An id claims once, so a repeated POST cannot ask the question twice.
///
/// # Errors
/// `NotFound` when the chat is gone or someone else's, `Conflict` when the id was used before in it.
pub(crate) async fn claim(
    state: &AppState,
    principal: &Principal,
    key: RunKey,
    wants_auto: bool,
) -> Result<RunStatus, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    // Committed with the claim: a turn stopped before routing must not leave its chat without the
    // mode the first message asked for.
    let owned: Option<String> = sqlx::query_scalar(
        "SELECT routing_mode FROM chat_sessions \
         WHERE id = $1 AND user_id = $2 AND deleted_at IS NULL \
           AND (expires_at IS NULL OR expires_at > now())",
    )
    .bind(key.session_id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let mode = owned.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    if wants_auto && mode != MODE_AUTO {
        promote_to_auto(&mut tx, principal, key.session_id).await?;
    }
    let status: Option<String> = sqlx::query_scalar(
        "INSERT INTO chat_runs \
           (id, tenant_id, session_id, user_id, status, claimed_at, lease_until) \
         VALUES ($1, $2, $3, $4, 'running', now(), now() + make_interval(secs => $5)) \
         ON CONFLICT (tenant_id, session_id, id) DO UPDATE \
           SET claimed_at = now(), lease_until = EXCLUDED.lease_until, updated_at = now() \
           WHERE chat_runs.status = 'cancelled' AND chat_runs.claimed_at IS NULL \
         RETURNING status",
    )
    .bind(key.run_id.as_uuid())
    .bind(principal.tenant_id.as_uuid())
    .bind(key.session_id)
    .bind(principal.user_id.as_uuid())
    .bind(LEASE_SECS)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let status = status.ok_or_else(|| {
        ApiError::new(ErrorCode::Conflict).message("This run id was already used in this chat")
    })?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(RunStatus::parse(&status))
}

/// Stops the run, or leaves the end it already has. An id this chat has not seen is recorded as
/// cancelled, so a question still on its way finds the Stop waiting.
///
/// # Errors
/// `NotFound` when the chat is not this person's.
pub(crate) async fn cancel(
    state: &AppState,
    principal: &Principal,
    key: RunKey,
) -> Result<RunStatus, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let status: Option<String> = sqlx::query_scalar(
        "INSERT INTO chat_runs (id, tenant_id, session_id, user_id, status) \
         SELECT $1, s.tenant_id, s.id, s.user_id, 'cancelled' FROM chat_sessions s \
         WHERE s.id = $2 AND s.user_id = $3 AND s.deleted_at IS NULL \
           AND (s.expires_at IS NULL OR s.expires_at > now()) \
         ON CONFLICT (tenant_id, session_id, id) DO UPDATE \
           SET status = CASE WHEN chat_runs.status IN ('queued', 'running') \
                             THEN 'cancelled' ELSE chat_runs.status END, \
               updated_at = now() \
         RETURNING status",
    )
    .bind(key.run_id.as_uuid())
    .bind(key.session_id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let status = status.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(RunStatus::parse(&status))
}

/// What a reconnecting client needs to know about a run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunState {
    pub status: RunStatus,
    /// A process still holds the lease, so more frames may come.
    pub alive: bool,
    /// The turn's messages are in the chat.
    pub stored: bool,
}

/// The run's state, or `None` when this person has no such run in this chat, or no such chat any
/// more: a deleted or expired chat takes its runs with it.
pub(crate) async fn state_of(
    state: &AppState,
    principal: &Principal,
    key: RunKey,
) -> Result<Option<RunState>, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let row: Option<(String, bool, bool)> = sqlx::query_as(
        "SELECT r.status, COALESCE(r.lease_until > now(), false), r.last_seq > 0 \
         FROM chat_runs r \
         JOIN chat_sessions s ON s.tenant_id = r.tenant_id AND s.id = r.session_id \
         WHERE r.id = $1 AND r.session_id = $2 AND r.user_id = $3 AND s.user_id = $3 \
           AND s.deleted_at IS NULL AND (s.expires_at IS NULL OR s.expires_at > now())",
    )
    .bind(key.run_id.as_uuid())
    .bind(key.session_id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(row.map(|(status, alive, stored)| RunState {
        status: RunStatus::parse(&status),
        alive,
        stored,
    }))
}

/// The chat's newest turn whose messages are not stored yet. A stopped turn counts until it has
/// stored what it keeps, which is when `last_seq` is set.
pub(super) async fn active(
    tx: &mut TenantTx<'_>,
    session_id: Uuid,
) -> Result<Option<Uuid>, ApiError> {
    sqlx::query_scalar(
        "SELECT id FROM chat_runs \
         WHERE session_id = $1 AND claimed_at IS NOT NULL AND lease_until > now() \
           AND (status = 'running' OR (status = 'cancelled' AND last_seq = 0)) \
         ORDER BY claimed_at DESC LIMIT 1",
    )
    .bind(session_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

/// Extends the lease. A cancelled run keeps its lease too: it still has an answer to check and store.
pub(super) async fn renew(
    state: &AppState,
    principal: &Principal,
    key: RunKey,
) -> Result<(), ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    sqlx::query(
        "UPDATE chat_runs SET lease_until = now() + make_interval(secs => $3), updated_at = now() \
         WHERE id = $1 AND session_id = $2 AND status IN ('running', 'cancelled')",
    )
    .bind(key.run_id.as_uuid())
    .bind(key.session_id)
    .bind(LEASE_SECS)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())
}

/// Locks the run row for the transaction that ends it, so a Stop lands wholly before or after it.
pub(super) async fn lock(tx: &mut TenantTx<'_>, key: RunKey) -> Result<RunStatus, ()> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM chat_runs WHERE id = $1 AND session_id = $2 FOR UPDATE",
    )
    .bind(key.run_id.as_uuid())
    .bind(key.session_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| ())?;
    Ok(status
        .as_deref()
        .map_or(RunStatus::Failed, RunStatus::parse))
}

/// What the run row keeps about a finished turn.
pub(super) struct RunEnd<'a> {
    pub status: RunStatus,
    pub last_seq: i64,
    pub agent_id: Option<Uuid>,
    pub agent_version_id: Option<Uuid>,
    pub prompt_revs: Option<&'a str>,
}

pub(super) async fn finish(tx: &mut TenantTx<'_>, key: RunKey, end: &RunEnd<'_>) -> Result<(), ()> {
    sqlx::query(
        "UPDATE chat_runs SET status = $3, last_seq = $4, agent_id = $5, agent_version_id = $6, \
                prompt_revs = $7, lease_until = now() + make_interval(secs => $8), \
                updated_at = now() \
         WHERE id = $1 AND session_id = $2",
    )
    .bind(key.run_id.as_uuid())
    .bind(key.session_id)
    .bind(end.status.as_str())
    .bind(end.last_seq)
    .bind(end.agent_id)
    .bind(end.agent_version_id)
    .bind(end.prompt_revs)
    .bind(CLOSING_SECS)
    .execute(tx.conn())
    .await
    .map(|_| ())
    .map_err(|_| ())
}

/// Ends a run that stored nothing: an early error or a panic. An end it already has stands.
pub(super) async fn abandon(
    state: &AppState,
    principal: &Principal,
    key: RunKey,
) -> Result<RunStatus, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    let status: Option<String> = sqlx::query_scalar(
        "UPDATE chat_runs \
         SET status = CASE WHEN status IN ('queued', 'running') THEN 'failed' ELSE status END, \
             lease_until = now() + make_interval(secs => $3), updated_at = now() \
         WHERE id = $1 AND session_id = $2 RETURNING status",
    )
    .bind(key.run_id.as_uuid())
    .bind(key.session_id)
    .bind(CLOSING_SECS)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(status
        .as_deref()
        .map_or(RunStatus::Failed, RunStatus::parse))
}
