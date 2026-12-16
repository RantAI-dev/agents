//! Proposal row loading, expiry and wire DTO projection shared by the proposal routes.

use agents_kernel::{ApiError, format_iso_utc};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::motion_proposal_dto::{
    MotionProposalDto, MotionProposalOutcomeDto, MotionProposalThreadRef,
};
use super::motion_proposal_generate::RETRY_AFTER_MS;
use crate::routes_workspace::common::internal;
use agents_worker::motion::StoredSelectedThread;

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
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
}

const PROPOSAL_SELECT: &str = "SELECT id, base_version, state, scope, allow_duration_change, \
    allow_asset_replacement, allow_reparenting, selected_threads_json, affected_scope_json, \
    operations_json, outcomes_json, candidate_digest, candidate_body, duration_delta_frames, \
    error_code, diagnostics_json, accepted_version, expires_at, created_at, updated_at \
    FROM prism_motion_proposals";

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
    row: &mut ProposalRow,
) -> Result<(), ApiError> {
    if row.expires_at > Utc::now() || row.state == "accepted" || row.state == "discarded" {
        return Ok(());
    }
    if row.state == "expired" {
        return Ok(());
    }
    sqlx::query(
        "UPDATE prism_motion_proposals \
         SET state = 'expired', operations_json = '[]'::jsonb, candidate_digest = NULL, \
             candidate_body = NULL, duration_delta_frames = 0, \
             diagnostics_json = '[\"Proposal expired.\"]'::jsonb, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_id)
    .bind(row.id)
    .execute(conn)
    .await
    .map_err(|_| internal())?;
    row.state = "expired".to_owned();
    row.operations_json = json!([]);
    row.candidate_digest = None;
    row.candidate_body = None;
    row.duration_delta_frames = 0;
    row.diagnostics_json = json!(["Proposal expired."]);
    Ok(())
}
