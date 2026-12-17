//! Persistence projections and expiry for Motion edit proposals.

use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_prism::derive_lineage_json;
use agents_worker::motion::{RETRY_AFTER_MS, StoredSelectedThread};
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::motion_proposal_dto::{
    MotionProposalDto, MotionProposalOutcomeDto, MotionProposalThreadRef,
};
use crate::routes_workspace::common::internal;

#[derive(Debug, sqlx::FromRow)]
pub(super) struct ProposalRow {
    pub(super) id: Uuid,
    pub(super) base_version: i32,
    pub(super) state: String,
    pub(super) scope: String,
    pub(super) allow_duration_change: bool,
    pub(super) allow_asset_replacement: bool,
    pub(super) allow_reparenting: bool,
    pub(super) selected_threads_json: Value,
    pub(super) affected_scope_json: Value,
    pub(super) operations_json: Value,
    pub(super) outcomes_json: Value,
    pub(super) candidate_digest: Option<String>,
    pub(super) candidate_body: Option<String>,
    pub(super) duration_delta_frames: i32,
    pub(super) error_code: Option<String>,
    pub(super) diagnostics_json: Value,
    pub(super) accepted_version: Option<i32>,
    pub(super) expires_at: DateTime<Utc>,
    pub(super) expired_now: bool,
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
}

const PROPOSAL_SELECT: &str = "SELECT id, base_version, state, scope, allow_duration_change, \
    allow_asset_replacement, allow_reparenting, selected_threads_json, affected_scope_json, \
    operations_json, outcomes_json, candidate_digest, candidate_body, duration_delta_frames, \
    error_code, diagnostics_json, accepted_version, expires_at, expires_at <= now() AS expired_now, \
    created_at, updated_at \
    FROM prism_motion_proposals";

/// States that may still expire. Terminal outcomes are immutable and accepted history is kept.
pub(super) const EXPIRABLE_STATES: &str = "('queued', 'generating', 'validating', 'ready')";

/// Performs the one conditional expiry transition, using the database clock and accepted guard.
/// Returns whether this call won the transition.
pub(super) async fn expire_proposal_if_due(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<bool, ApiError> {
    let updated = sqlx::query(&format!(
        "UPDATE prism_motion_proposals \
         SET state = 'expired', operations_json = '[]'::jsonb, candidate_digest = NULL, \
             candidate_body = NULL, duration_delta_frames = 0, \
             diagnostics_json = '[\"Proposal expired.\"]'::jsonb, updated_at = now() \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 \
           AND accepted_version IS NULL AND expires_at <= now() \
           AND state IN {EXPIRABLE_STATES}"
    ))
    .bind(tenant_id)
    .bind(prism_id)
    .bind(proposal_id)
    .execute(conn)
    .await
    .map_err(|_| internal())?
    .rows_affected()
        == 1;
    Ok(updated)
}

pub(super) fn proposal_dto(row: ProposalRow) -> Result<MotionProposalDto, ApiError> {
    let selected: Vec<StoredSelectedThread> =
        serde_json::from_value(row.selected_threads_json).map_err(|_| internal())?;
    let threads = selected
        .into_iter()
        .map(|thread| MotionProposalThreadRef {
            root_id: thread.root_id,
            thread_revision: thread.thread_revision,
            placement_revision: thread.placement_revision,
        })
        .collect();
    let operations: Vec<Value> =
        serde_json::from_value(row.operations_json).map_err(|_| internal())?;
    let outcomes: Vec<MotionProposalOutcomeDto> = if row.state == "failed" {
        Vec::new()
    } else {
        serde_json::from_value(row.outcomes_json).map_err(|_| internal())?
    };
    let diagnostics: Vec<String> =
        serde_json::from_value(row.diagnostics_json).map_err(|_| internal())?;
    let retry_after_ms = matches!(row.state.as_str(), "queued" | "generating" | "validating")
        .then_some(RETRY_AFTER_MS);
    Ok(MotionProposalDto {
        id: row.id,
        base_version: row.base_version,
        state: row.state,
        scope: row.scope,
        allow_duration_change: row.allow_duration_change,
        allow_asset_replacement: row.allow_asset_replacement,
        allow_reparenting: row.allow_reparenting,
        duration_delta_frames: row.duration_delta_frames,
        threads,
        operations,
        outcomes,
        affected_scope: row.affected_scope_json,
        lineage: None,
        candidate_digest: row.candidate_digest,
        candidate_body: row.candidate_body,
        error_code: row.error_code,
        diagnostics,
        accepted_version: row.accepted_version,
        expires_at: format_iso_utc(row.expires_at),
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
        retry_after_ms,
    })
}

/// Computes the explicit lineage JSON from the proposal's base version to its candidate body.
/// Ready/accepted proposals expose it so the compare view never infers timing from durations.
pub(super) async fn proposal_lineage(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    row: &ProposalRow,
) -> Result<Option<Value>, ApiError> {
    let Some(candidate_body) = row.candidate_body.as_deref() else {
        return Ok(None);
    };
    if row.operations_json.as_array().is_none_or(Vec::is_empty) {
        return Ok(None);
    }
    let base_body: Option<String> = sqlx::query_scalar(
        "SELECT body_content FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(row.base_version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| internal())?;
    let Some(base_body) = base_body else {
        return Ok(None);
    };
    let Some(target_version) = row.base_version.checked_add(1) else {
        return Ok(None);
    };
    let operations: Vec<Value> =
        serde_json::from_value(row.operations_json.clone()).unwrap_or_default();
    Ok(derive_lineage_json(
        row.base_version,
        target_version,
        &base_body,
        candidate_body,
        &operations,
    ))
}

pub(super) async fn load_proposal(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<Option<ProposalRow>, ApiError> {
    let sql = format!("{PROPOSAL_SELECT} WHERE tenant_id = $1 AND prism_id = $2 AND id = $3");
    sqlx::query_as::<_, ProposalRow>(&sql)
        .bind(tenant_id)
        .bind(prism_id)
        .bind(proposal_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| internal())
}

pub(super) async fn expire_if_needed(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
    row: &mut ProposalRow,
) -> Result<(), ApiError> {
    let expirable = matches!(
        row.state.as_str(),
        "queued" | "generating" | "validating" | "ready"
    );
    if !expirable || (!row.expired_now && row.state != "expired") {
        return Ok(());
    }
    let changed = expire_proposal_if_due(conn, tenant_id, prism_id, proposal_id).await?;
    if changed {
        if let Some(fresh) = load_proposal(conn, tenant_id, prism_id, proposal_id).await? {
            *row = fresh;
        }
        return Ok(());
    }
    // Another transaction may have won the transition (accept, discard, refresh). Refetch the
    // winner so a stale read can never reverse it.
    if let Some(fresh) = load_proposal(conn, tenant_id, prism_id, proposal_id).await? {
        *row = fresh;
    }
    Ok(())
}

/// Locks the live proposal row before a cached acceptance replay is returned.
pub(super) async fn require_live_proposal_for_replay(
    conn: &mut sqlx::PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    proposal_id: Uuid,
) -> Result<(), ApiError> {
    let live: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM prism_motion_proposals \
         WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 FOR SHARE",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(proposal_id)
    .fetch_optional(conn)
    .await
    .map_err(|_| crate::routes_workspace::common::internal())?;
    if live.is_none() {
        return Err(ApiError::new(ErrorCode::NotFound));
    }
    Ok(())
}
