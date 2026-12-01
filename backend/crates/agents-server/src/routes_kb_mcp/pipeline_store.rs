//! Durable persistence for resumable pipeline runs.
//!
//! `pipeline_run_steps` is the source of truth for step state; `pipeline_runs.step_states_json` is
//! rewritten from it on every transition so existing readers and the Phase 4 contract test keep
//! seeing exactly the same JSON document they always did.

use agents_db::TenantTx;
use agents_kernel::{ApiError, format_iso_utc};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::types::Json as Jsonb;
use uuid::Uuid;

use super::dto::{PipelineRunDto, PipelineStepDto, PipelineStepStateDto};
use crate::routes_workspace::common::{internal, next_cursor, page_limit};

pub(super) const PENDING: &str = "pending";
pub(super) const AWAITING_APPROVAL: &str = "awaiting_approval";
pub(super) const RUNNING: &str = "running";
pub(super) const SUCCEEDED: &str = "succeeded";
pub(super) const FAILED: &str = "failed";
pub(super) const CANCELLED: &str = "cancelled";

/// True for the three states from which a run can never advance again.
pub(super) fn is_terminal(status: &str) -> bool {
    matches!(status, SUCCEEDED | FAILED | CANCELLED)
}

const RUN_COLUMNS: &str = "id, pipeline_id, actor_user_id, status, step_states_json, \
     pipeline_version, idempotency_key, input_json, kb_scope_ids, authz_epoch, error_summary, \
     created_at, updated_at";

#[derive(Debug, sqlx::FromRow)]
pub(super) struct RunRow {
    pub id: Uuid,
    pub pipeline_id: Uuid,
    pub actor_user_id: Uuid,
    pub status: String,
    pub step_states_json: Jsonb<Vec<PipelineStepStateDto>>,
    pub pipeline_version: i32,
    pub idempotency_key: Option<String>,
    pub input_json: Option<Jsonb<Value>>,
    pub kb_scope_ids: Option<Vec<Uuid>>,
    pub authz_epoch: i32,
    pub error_summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl RunRow {
    /// The caller's original pipeline input, if one was supplied.
    pub(super) fn input(&self) -> Option<&str> {
        self.input_json
            .as_ref()
            .and_then(|json| json.0.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
    }
}

pub(super) fn run_dto(row: RunRow) -> PipelineRunDto {
    PipelineRunDto {
        id: row.id,
        pipeline_id: row.pipeline_id,
        status: row.status,
        step_states: row.step_states_json.0,
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
        pipeline_version: Some(row.pipeline_version),
        idempotency_key: row.idempotency_key,
        error_summary: row.error_summary,
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct StepRow {
    pub step_index: i32,
    pub status: String,
    pub attempt: i32,
    pub invocation_id: Option<Uuid>,
    pub output_json: Option<Jsonb<Value>>,
    pub error_summary: Option<String>,
}

const STEP_COLUMNS: &str = "step_index, status, attempt, invocation_id, output_json, error_summary";

/// Renders the durable step rows as the wire DTO, in step order.
pub(super) fn step_states(rows: &[StepRow]) -> Vec<PipelineStepStateDto> {
    rows.iter()
        .map(|row| PipelineStepStateDto {
            index: u8::try_from(row.step_index).unwrap_or(u8::MAX),
            status: row.status.clone(),
            output: row.output_json.as_ref().map(|json| json.0.clone()),
            invocation_id: row.invocation_id,
            attempt: Some(row.attempt),
            error: row.error_summary.clone(),
        })
        .collect()
}

/// Creates the `(pipeline, version)` snapshot row if the pipeline predates this table.
///
/// `ON CONFLICT DO NOTHING` keeps an already-frozen snapshot immutable: a later edit that bumps
/// `pipelines.version` writes a *new* row instead of rewriting this one.
pub(super) async fn ensure_version(
    tx: &mut TenantTx<'_>,
    pipeline_id: Uuid,
    version: i32,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO pipeline_versions (tenant_id, pipeline_id, version, steps_json, created_by) \
         SELECT p.tenant_id, p.id, p.version, p.steps_json, p.owner_user_id \
         FROM pipelines p WHERE p.id = $1 AND p.version = $2 AND p.deleted_at IS NULL \
         ON CONFLICT (tenant_id, pipeline_id, version) DO NOTHING",
    )
    .bind(pipeline_id)
    .bind(version)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}

/// The immutable step list a run pinned at start time.
pub(super) async fn pinned_steps(
    tx: &mut TenantTx<'_>,
    pipeline_id: Uuid,
    version: i32,
) -> Result<Vec<PipelineStepDto>, ApiError> {
    let stored: Option<Jsonb<Vec<PipelineStepDto>>> = sqlx::query_scalar(
        "SELECT steps_json FROM pipeline_versions WHERE pipeline_id = $1 AND version = $2",
    )
    .bind(pipeline_id)
    .bind(version)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    match stored {
        Some(json) => Ok(json.0),
        // A pipeline created before 0026 whose snapshot backfill ran while it was being deleted.
        None => {
            let fallback: Option<Jsonb<Vec<PipelineStepDto>>> = sqlx::query_scalar(
                "SELECT steps_json FROM pipelines WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(pipeline_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            fallback
                .map(|json| json.0)
                .ok_or_else(|| ApiError::new(agents_kernel::ErrorCode::NotFound))
        }
    }
}

/// Inserts the run header, returning the stored row; `None` means the idempotency key was taken.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per persisted column, kept explicit for review"
)]
pub(super) async fn insert_run(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    pipeline_id: Uuid,
    actor_user_id: Uuid,
    pipeline_version: i32,
    status: &str,
    states: &[PipelineStepStateDto],
    idempotency_key: Option<&str>,
    input: Option<&str>,
    kb_scope_ids: Option<&[Uuid]>,
    authz_epoch: i32,
) -> Result<Option<RunRow>, ApiError> {
    let states_json = Jsonb(states.to_vec());
    let input_json = input.map(|text| Jsonb(Value::String(text.to_owned())));
    let sql = format!(
        "INSERT INTO pipeline_runs \
           (id, tenant_id, pipeline_id, actor_user_id, status, step_states_json, \
            pipeline_version, idempotency_key, input_json, kb_scope_ids, authz_epoch) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
         ON CONFLICT (tenant_id, pipeline_id, actor_user_id, idempotency_key) \
           WHERE idempotency_key IS NOT NULL DO NOTHING \
         RETURNING {RUN_COLUMNS}"
    );
    sqlx::query_as::<_, RunRow>(&sql)
        .bind(run_id)
        .bind(tx.tenant_id().as_uuid())
        .bind(pipeline_id)
        .bind(actor_user_id)
        .bind(status)
        .bind(states_json)
        .bind(pipeline_version)
        .bind(idempotency_key)
        .bind(input_json)
        .bind(kb_scope_ids)
        .bind(authz_epoch)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())
}

/// Persists one durable row per step, all `pending`.
pub(super) async fn insert_steps(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    steps: &[PipelineStepDto],
) -> Result<(), ApiError> {
    for (index, step) in steps.iter().enumerate() {
        sqlx::query(
            "INSERT INTO pipeline_run_steps \
               (id, tenant_id, run_id, step_index, step_name, tool_name, server_id, tool_id, status) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(Uuid::now_v7())
        .bind(tx.tenant_id().as_uuid())
        .bind(run_id)
        .bind(i32::try_from(index).unwrap_or(i32::MAX))
        .bind(&step.name)
        .bind(&step.tool_name)
        .bind(step.server_id)
        .bind(step.tool_id)
        .bind(PENDING)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
    }
    Ok(())
}

pub(super) async fn find_idempotent(
    tx: &mut TenantTx<'_>,
    pipeline_id: Uuid,
    actor_user_id: Uuid,
    key: &str,
) -> Result<Option<RunRow>, ApiError> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM pipeline_runs \
         WHERE pipeline_id = $1 AND actor_user_id = $2 AND idempotency_key = $3 \
         ORDER BY created_at ASC LIMIT 1"
    );
    sqlx::query_as::<_, RunRow>(&sql)
        .bind(pipeline_id)
        .bind(actor_user_id)
        .bind(key)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())
}

pub(super) async fn load_run(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
) -> Result<Option<RunRow>, ApiError> {
    let sql = format!("SELECT {RUN_COLUMNS} FROM pipeline_runs WHERE id = $1");
    sqlx::query_as::<_, RunRow>(&sql)
        .bind(run_id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())
}

pub(super) async fn load_steps(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
) -> Result<Vec<StepRow>, ApiError> {
    let sql = format!(
        "SELECT {STEP_COLUMNS} FROM pipeline_run_steps WHERE run_id = $1 ORDER BY step_index ASC"
    );
    sqlx::query_as::<_, StepRow>(&sql)
        .bind(run_id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())
}

pub(super) async fn page_runs(
    tx: &mut TenantTx<'_>,
    pipeline_id: Uuid,
    cursor: Option<Uuid>,
    limit: i64,
) -> Result<(Vec<RunRow>, Option<Uuid>), ApiError> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM pipeline_runs \
         WHERE pipeline_id = $1 AND ($2::uuid IS NULL OR id < $2) \
         ORDER BY id DESC LIMIT $3"
    );
    let rows: Vec<RunRow> = sqlx::query_as(&sql)
        .bind(pipeline_id)
        .bind(cursor)
        .bind(limit)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
    let next = next_cursor(&rows, |row| row.id, limit);
    Ok((rows, next))
}

/// Clamps a client page size exactly like every other list route.
pub(super) fn clamp_limit(limit: Option<i64>) -> i64 {
    page_limit(limit)
}

/// Atomically claims one step for execution, returning the new attempt count.
///
/// `None` means another caller already claimed (or terminalized) the step, which is exactly how a
/// concurrent resume is detected: the second caller must then fail without touching the upstream.
pub(super) async fn claim_step(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    step_index: i32,
) -> Result<Option<i32>, ApiError> {
    sqlx::query_scalar(
        "UPDATE pipeline_run_steps \
         SET status = $3, attempt = attempt + 1, started_at = now(), updated_at = now() \
         WHERE run_id = $1 AND step_index = $2 AND status IN ('pending', 'awaiting_approval') \
         RETURNING attempt",
    )
    .bind(run_id)
    .bind(step_index)
    .bind(RUNNING)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())
}

/// Records a step transition (`succeeded` / `failed` / `awaiting_approval` / `cancelled`).
pub(super) async fn mark_step(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    step_index: i32,
    status: &str,
    invocation_id: Option<Uuid>,
    output: Option<&Value>,
    error: Option<&str>,
) -> Result<(), ApiError> {
    let output_json = output.map(|value| Jsonb(value.clone()));
    sqlx::query(
        "UPDATE pipeline_run_steps \
         SET status = $3, invocation_id = COALESCE($4, invocation_id), output_json = $5, \
             error_summary = $6, finished_at = CASE WHEN $3 = 'running' THEN NULL ELSE now() END, \
             updated_at = now() \
         WHERE run_id = $1 AND step_index = $2",
    )
    .bind(run_id)
    .bind(step_index)
    .bind(status)
    .bind(invocation_id)
    .bind(output_json)
    .bind(error)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}

/// Rewrites `pipeline_runs` from the step rows and returns the refreshed header.
pub(super) async fn sync_run(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    status: &str,
    error_summary: Option<&str>,
) -> Result<RunRow, ApiError> {
    let rows = load_steps(tx, run_id).await?;
    let states = Jsonb(step_states(&rows));
    let sql = format!(
        "UPDATE pipeline_runs \
         SET status = $2, step_states_json = $3, error_summary = $4, updated_at = now() \
         WHERE id = $1 RETURNING {RUN_COLUMNS}"
    );
    sqlx::query_as::<_, RunRow>(&sql)
        .bind(run_id)
        .bind(status)
        .bind(states)
        .bind(error_summary)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| ApiError::new(agents_kernel::ErrorCode::NotFound))
}

/// One recorded human decision on the `mcp_invocations` row a paused step is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InvocationDecision {
    Pending,
    Expired,
    Approved,
    Denied,
    Missing,
}

pub(super) async fn invocation_decision(
    tx: &mut TenantTx<'_>,
    invocation_id: Uuid,
    actor_user_id: Uuid,
) -> Result<InvocationDecision, ApiError> {
    let row: Option<(String, bool)> = sqlx::query_as(
        "SELECT decision, expires_at <= now() FROM mcp_invocations \
         WHERE id = $1 AND actor_user_id = $2",
    )
    .bind(invocation_id)
    .bind(actor_user_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(match row {
        None => InvocationDecision::Missing,
        Some((decision, expired)) => match decision.as_str() {
            "approved" => InvocationDecision::Approved,
            "denied" => InvocationDecision::Denied,
            "expired" => InvocationDecision::Expired,
            _ if expired => InvocationDecision::Expired,
            _ => InvocationDecision::Pending,
        },
    })
}
