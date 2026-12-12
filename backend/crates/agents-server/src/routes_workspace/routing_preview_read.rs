//! Reading routing previews back out (`docs/design/routing-examples.md`): the preview row, its
//! stored paired verdicts, and names resolved only for agents the reader may use.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, format_iso_utc, format_iso_utc_opt};
use chrono::{DateTime, Utc};
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::common::internal;
use super::routing_preview_dto::{
    RoutingPreviewChangeDto, RoutingPreviewDto, RoutingPreviewSourceDto, RoutingPreviewSummaryDto,
};
use super::routing_preview_runner::StoredPreview;
use super::routing_tests_read::{resolve_names, stored_to_dto};
use crate::routes_workspace::routing_eval::StoredRoutingResult;

#[derive(sqlx::FromRow)]
pub(super) struct PreviewRow {
    pub(super) id: Uuid,
    pub(super) status: String,
    pub(super) engine: Option<String>,
    pub(super) proposal_agent_id: Option<Uuid>,
    pub(super) proposal_text: Option<String>,
    pub(super) total_cases: i32,
    pub(super) completed_cases: i32,
    pub(super) error_code: Option<String>,
    pub(super) preview: Option<Jsonb<StoredPreview>>,
    pub(super) created_at: DateTime<Utc>,
    pub(super) finished_at: Option<DateTime<Utc>>,
}

pub(super) const PREVIEW_ROW_COLUMNS: &str = "id, status, engine, proposal_agent_id, proposal_text, \
    total_cases, completed_cases, error_code, preview, created_at, finished_at";

fn result_names(ids: &mut Vec<Uuid>, result: &StoredRoutingResult) {
    if let Some(agent_id) = result.picked_agent_id {
        ids.push(agent_id);
    }
    if let Some(agent_id) = result.runner_up_agent_id {
        ids.push(agent_id);
    }
}

pub(super) async fn preview_dto_with_results(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    row: PreviewRow,
) -> Result<RoutingPreviewDto, ApiError> {
    let mut ids: Vec<Uuid> = Vec::new();
    if let Some(agent_id) = row.proposal_agent_id {
        ids.push(agent_id);
    }
    if let Some(stored) = &row.preview {
        if let Some(source) = &stored.0.source {
            result_names(&mut ids, &source.before);
            result_names(&mut ids, &source.after);
        }
        for change in &stored.0.changes {
            result_names(&mut ids, &change.before);
            result_names(&mut ids, &change.after);
        }
    }
    let names = resolve_names(tx, principal, &ids).await?;
    let agent_id = row.proposal_agent_id.unwrap_or_else(Uuid::nil);
    let (summary, source, changes, answered_engine, answered_model) = match row.preview {
        Some(stored) => {
            let stored = stored.0;
            let summary = stored.summary.map(|summary| RoutingPreviewSummaryDto {
                checked: summary.checked,
                fixed: summary.fixed,
                broken: summary.broken,
                still_wrong: summary.still_wrong,
                silent: summary.silent,
                unavailable: summary.unavailable,
            });
            let source = stored.source.map(|source| RoutingPreviewSourceDto {
                before: stored_to_dto(&source.before, &names),
                after: stored_to_dto(&source.after, &names),
            });
            let changes: Vec<RoutingPreviewChangeDto> = stored
                .changes
                .into_iter()
                .map(|change| RoutingPreviewChangeDto {
                    case_id: change.case_id,
                    kind: change.kind,
                    before: stored_to_dto(&change.before, &names),
                    after: stored_to_dto(&change.after, &names),
                })
                .collect();
            (
                summary,
                source,
                changes,
                stored.answered_engine,
                stored.answered_model,
            )
        }
        None => (None, None, Vec::new(), None, None),
    };
    Ok(RoutingPreviewDto {
        id: row.id,
        status: row.status,
        agent_id,
        agent_name: names.get(&agent_id).cloned(),
        text: row.proposal_text.unwrap_or_default(),
        engine: row.engine,
        answered_engine,
        answered_model,
        total_cases: row.total_cases,
        completed_cases: row.completed_cases,
        error_code: row.error_code,
        summary,
        source,
        changes,
        created_at: format_iso_utc(row.created_at),
        finished_at: format_iso_utc_opt(row.finished_at),
    })
}

pub(super) async fn preview_exists(tx: &mut TenantTx<'_>, id: Uuid) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM routing_test_runs \
         WHERE id = $1 AND proposal_agent_id IS NOT NULL)",
    )
    .bind(id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())
}
