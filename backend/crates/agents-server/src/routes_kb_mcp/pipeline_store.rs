//! Durable persistence for resumable pipeline runs.
//!
//! `pipeline_run_steps` is the source of truth for step state; `pipeline_runs.step_states_json` is
//! rewritten from it on every transition so existing readers and the Phase 4 contract test keep
//! seeing exactly the same JSON document they always did.
//!
//! Two invariants live in this module because they are the only place they can be enforced:
//!
//! * **Step leases and fencing.** Executing a step requires claiming it first, which bumps the
//!   attempt and the `fencing_token`, and stamps a short lease. Every completion write is fenced on
//!   `(attempt, fencing_token, status = 'running')` and on the parent run not being terminal, so a
//!   late worker can never resurrect a cancelled run or overwrite a newer attempt. A lease that
//!   expires is recovered explicitly (see [`recover_expired_leases`]).
//! * **Runner-scoped projection.** A run belongs to one runner, whose personal MCP credentials and
//!   private KBs may have produced its outputs. Same-tenant readers get a metadata-only view
//!   ([`PipelineRunDto::outputs_redacted`]), never another runner's step outputs.

use std::collections::BTreeSet;

use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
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
/// A step whose remote side effect may or may not have happened. Never re-executed automatically.
pub(super) const OUTCOME_UNKNOWN: &str = "outcome_unknown";

/// `pipeline_runs.kb_scope_mode` for a run started with an explicit (possibly empty) KB list.
pub(super) const KB_SCOPE_RESTRICTED: &str = "restricted";
/// `pipeline_runs.kb_scope_mode` for a run that never narrowed its KB scope.
pub(super) const KB_SCOPE_UNRESTRICTED: &str = "unrestricted";

/// How long one worker owns a claimed step before another caller may recover it.
///
/// It must exceed the worst-case live dispatch, which is a session initialize, a tool call and any
/// token refresh, each capped by the MCP client's own 15-second request timeout. Anything shorter
/// risks reclaiming a call that is still in flight, and a `read_only` reclaim would then run the
/// same query twice.
pub(super) const LEASE_SECONDS: i32 = 120;

/// Written onto a step whose lease expired while it was executing a side-effecting tool.
pub(super) const LEASE_EXPIRED_SUMMARY: &str =
    "Step execution lease expired before completion; outcome is unknown";

/// Run-level summary for a run failed by lease recovery.
pub(super) const OUTCOME_UNKNOWN_RUN_SUMMARY: &str =
    "A step's remote outcome is unknown after its execution lease expired";

/// Run-level summary shown to a same-tenant viewer who is not the runner.
pub(super) const REDACTED_ERROR_SUMMARY: &str =
    "Run did not succeed; details are visible only to its runner";

/// True for the three states from which a run can never advance again.
pub(super) fn is_terminal(status: &str) -> bool {
    matches!(status, SUCCEEDED | FAILED | CANCELLED)
}

const RUN_COLUMNS: &str = "id, pipeline_id, actor_user_id, status, step_states_json, \
     pipeline_version, idempotency_key, input_json, kb_scope_ids, kb_scope_mode, authz_epoch, \
     error_summary, created_at, updated_at";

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
    pub kb_scope_mode: String,
    pub authz_epoch: i32,
    pub error_summary: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl RunRow {
    /// The caller's original pipeline input, exactly as it was supplied.
    pub(super) fn input_value(&self) -> Option<&Value> {
        self.input_json.as_ref().map(|json| &json.0)
    }

    /// The run's KB narrowing: `None` is unrestricted, `Some(ids)` is restricted to exactly `ids`.
    ///
    /// `Some(vec![])` is meaningful and must survive a resume: a restricted run with no KBs
    /// searches nothing. Reading the mode (not just the id array) is what makes that durable.
    ///
    /// An id array is honoured even when the mode says `unrestricted`, because a run written before
    /// the mode column existed could only have stored one by explicitly narrowing. Fail closed.
    pub(super) fn kb_narrowing(&self) -> Option<Vec<Uuid>> {
        match self.kb_scope_ids.as_deref() {
            Some(ids) => Some(ids.to_vec()),
            None if self.kb_scope_mode == KB_SCOPE_RESTRICTED => Some(Vec::new()),
            None => None,
        }
    }
}

/// The runner's full view of a run, including step outputs.
pub(super) fn run_dto(row: RunRow) -> PipelineRunDto {
    let states = row.step_states_json.0.clone();
    project(row, states, false)
}

/// Projects a run with an explicit step list, honoring the viewer's relationship to the runner.
pub(super) fn run_dto_for_viewer(
    row: RunRow,
    states: Vec<PipelineStepStateDto>,
    redact: bool,
) -> PipelineRunDto {
    project(row, states, redact)
}

fn project(row: RunRow, states: Vec<PipelineStepStateDto>, redact: bool) -> PipelineRunDto {
    PipelineRunDto {
        id: row.id,
        pipeline_id: row.pipeline_id,
        status: row.status,
        step_states: if redact {
            redacted_states(states)
        } else {
            states
        },
        created_at: format_iso_utc(row.created_at),
        updated_at: format_iso_utc(row.updated_at),
        pipeline_version: Some(row.pipeline_version),
        // An idempotency key is caller-chosen and can itself be a secret, so it is runner-scoped.
        idempotency_key: if redact { None } else { row.idempotency_key },
        error_summary: if redact {
            row.error_summary.map(|_| REDACTED_ERROR_SUMMARY.to_owned())
        } else {
            row.error_summary
        },
        outputs_redacted: redact.then_some(true),
    }
}

/// Strips everything that could carry another runner's data or consent handle.
fn redacted_states(states: Vec<PipelineStepStateDto>) -> Vec<PipelineStepStateDto> {
    states
        .into_iter()
        .map(|state| PipelineStepStateDto {
            output: None,
            error: None,
            invocation_id: None,
            ..state
        })
        .collect()
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct StepRow {
    pub run_id: Uuid,
    pub step_index: i32,
    pub status: String,
    pub attempt: i32,
    pub invocation_id: Option<Uuid>,
    pub output_json: Option<Jsonb<Value>>,
    pub error_summary: Option<String>,
}

const STEP_COLUMNS: &str =
    "run_id, step_index, status, attempt, invocation_id, output_json, error_summary";

/// Renders one durable step row as the wire DTO.
pub(super) fn step_state(row: &StepRow) -> PipelineStepStateDto {
    PipelineStepStateDto {
        index: u8::try_from(row.step_index).unwrap_or(u8::MAX),
        status: row.status.clone(),
        output: row.output_json.as_ref().map(|json| json.0.clone()),
        invocation_id: row.invocation_id,
        attempt: Some(row.attempt),
        error: row.error_summary.clone(),
        output_withheld: None,
    }
}

/// Renders the durable step rows as the wire DTO, in step order.
pub(super) fn step_states(rows: &[StepRow]) -> Vec<PipelineStepStateDto> {
    rows.iter().map(step_state).collect()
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
///
/// Deliberately strict: the mutable `pipelines.steps_json` is never a fallback. A run whose
/// snapshot is gone cannot be trusted to mean what it started as, so it fails loudly instead of
/// silently executing a newer definition.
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
    stored.map(|json| json.0).ok_or_else(|| {
        tracing::error!(
            pipeline_id = %pipeline_id,
            version,
            "pipeline_versions snapshot is missing; refusing to fall back to pipelines.steps_json"
        );
        internal()
    })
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
    input: Option<&Value>,
    kb_scope_ids: Option<&[Uuid]>,
    authz_epoch: i32,
) -> Result<Option<RunRow>, ApiError> {
    let states_json = Jsonb(states.to_vec());
    let input_json = input.map(|value| Jsonb(value.clone()));
    // The mode, not the presence of an id list, distinguishes "no KBs" from "every KB".
    let kb_scope_mode = if kb_scope_ids.is_some() {
        KB_SCOPE_RESTRICTED
    } else {
        KB_SCOPE_UNRESTRICTED
    };
    let sql = format!(
        "INSERT INTO pipeline_runs \
           (id, tenant_id, pipeline_id, actor_user_id, status, step_states_json, \
            pipeline_version, idempotency_key, input_json, kb_scope_ids, kb_scope_mode, authz_epoch) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) \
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
        .bind(kb_scope_mode)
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

/// Batch-loads the step rows of a whole page of runs in **one** query.
///
/// A per-run query would make `GET /v1/pipelines/{id}/runs` O(page) round trips; this keeps it at
/// one regardless of page size.
pub(super) async fn load_steps_for_runs(
    tx: &mut TenantTx<'_>,
    run_ids: &[Uuid],
) -> Result<Vec<StepRow>, ApiError> {
    if run_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {STEP_COLUMNS} FROM pipeline_run_steps \
         WHERE run_id = ANY($1) ORDER BY run_id ASC, step_index ASC"
    );
    sqlx::query_as::<_, StepRow>(&sql)
        .bind(run_ids)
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

/// The fencing handle one worker holds for one step attempt.
///
/// `attempt` and `fencing_token` are read back from the atomic claim, so a completion can prove it
/// still owns the attempt it executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Lease {
    pub attempt: i32,
    pub fencing_token: i64,
}

/// Atomically claims one step attempt for execution.
///
/// Sets `running`, bumps `attempt` and `fencing_token`, and stamps a lease — all committed by the
/// caller *before* any outbound I/O. `None` means another caller already claimed (or terminalized)
/// the step, or the parent run reached a terminal state, which is exactly how a concurrent resume
/// is detected: the second caller must then fail without touching the upstream.
pub(super) async fn claim_step(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    step_index: i32,
    lease_owner: Uuid,
    lease_seconds: i32,
) -> Result<Option<Lease>, ApiError> {
    let claimed: Option<(i32, i64)> = sqlx::query_as(
        "UPDATE pipeline_run_steps AS s \
         SET status = $3, attempt = s.attempt + 1, started_at = now(), updated_at = now(), \
             lease_owner = $4, lease_expires_at = now() + ($5::int * interval '1 second'), \
             fencing_token = s.fencing_token + 1 \
         WHERE s.run_id = $1 AND s.step_index = $2 \
           AND s.status IN ('pending', 'awaiting_approval') \
           AND EXISTS (SELECT 1 FROM pipeline_runs r WHERE r.id = s.run_id \
                       AND r.status NOT IN ('cancelled', 'succeeded', 'failed')) \
         RETURNING s.attempt, s.fencing_token",
    )
    .bind(run_id)
    .bind(step_index)
    .bind(RUNNING)
    .bind(lease_owner)
    .bind(lease_seconds)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(claimed.map(|(attempt, fencing_token)| Lease {
        attempt,
        fencing_token,
    }))
}

/// Applies one fenced step completion, returning `false` when the write was fenced out.
///
/// The predicate is the whole point: the row must still be the exact attempt this worker claimed,
/// still carry its fencing token, still be `running`, and the parent run must not have become
/// terminal. A concurrent cancel, a reclaimed lease, or a newer attempt all make `rows_affected`
/// zero, and the caller must then report the current database state instead of its own result.
#[allow(
    clippy::too_many_arguments,
    reason = "the fence plus the persisted columns, kept explicit for review"
)]
pub(super) async fn complete_step(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    step_index: i32,
    lease: Lease,
    status: &str,
    invocation_id: Option<Uuid>,
    output: Option<&Value>,
    error: Option<&str>,
) -> Result<bool, ApiError> {
    let output_json = output.map(|value| Jsonb(value.clone()));
    let result = sqlx::query(
        "UPDATE pipeline_run_steps AS s \
         SET status = $5, invocation_id = COALESCE($6, s.invocation_id), output_json = $7, \
             error_summary = $8, lease_owner = NULL, lease_expires_at = NULL, \
             finished_at = now(), updated_at = now() \
         WHERE s.run_id = $1 AND s.step_index = $2 AND s.attempt = $3 AND s.fencing_token = $4 \
           AND s.status = 'running' \
           AND EXISTS (SELECT 1 FROM pipeline_runs r WHERE r.id = s.run_id \
                       AND r.status NOT IN ('cancelled', 'succeeded', 'failed'))",
    )
    .bind(run_id)
    .bind(step_index)
    .bind(lease.attempt)
    .bind(lease.fencing_token)
    .bind(status)
    .bind(invocation_id)
    .bind(output_json)
    .bind(error)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(result.rows_affected() > 0)
}

/// Records a step transition that happens *outside* a claimed attempt (a pre-execution refusal).
///
/// Guarded on the parent run so a refusal racing a cancel cannot reopen a cancelled step, and on the
/// step so it cannot end one that another caller has claimed: that attempt may already have had its
/// effect, and its result would be lost. Returns whether the step was still unclaimed.
pub(super) async fn mark_step(
    tx: &mut TenantTx<'_>,
    run_id: Uuid,
    step_index: i32,
    status: &str,
    invocation_id: Option<Uuid>,
    output: Option<&Value>,
    error: Option<&str>,
) -> Result<bool, ApiError> {
    let output_json = output.map(|value| Jsonb(value.clone()));
    let result = sqlx::query(
        "UPDATE pipeline_run_steps AS s \
         SET status = $3, invocation_id = COALESCE($4, s.invocation_id), output_json = $5, \
             error_summary = $6, finished_at = CASE WHEN $3 = 'running' THEN NULL ELSE now() END, \
             updated_at = now() \
         WHERE s.run_id = $1 AND s.step_index = $2 \
           AND s.status IN ('pending', 'awaiting_approval') \
           AND EXISTS (SELECT 1 FROM pipeline_runs r WHERE r.id = s.run_id \
                       AND r.status NOT IN ('succeeded', 'failed', 'cancelled'))",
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
    Ok(result.rows_affected() > 0)
}

/// Rewrites `pipeline_runs` from the step rows and returns the refreshed header.
///
/// A terminal run is never reopened: if the requested status would reopen one, the current row is
/// returned unchanged so the caller observes what actually happened.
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
         WHERE id = $1 \
           AND (status NOT IN ('succeeded', 'failed', 'cancelled') OR status = $2) \
         RETURNING {RUN_COLUMNS}"
    );
    let updated = sqlx::query_as::<_, RunRow>(&sql)
        .bind(run_id)
        .bind(status)
        .bind(states)
        .bind(error_summary)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
    match updated {
        Some(row) => Ok(row),
        None => load_run(tx, run_id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound)),
    }
}

/// Recovers every step lease that expired before its worker finished, for one run or the tenant.
///
/// Two outcomes, chosen by whether the step's side effect is safe to repeat:
///
/// * **Side-effecting** (an MCP tool that is not classified `read_only`, an unclassified tool, or an
///   MCP step whose tool row is gone): the step becomes `outcome_unknown` — we cannot know whether
///   the remote call landed — and the run is failed. It is never re-executed, because a silent
///   double write is worse than a failed run.
/// * **Pure** (`echo`, `kb_search`, and MCP tools classified `read_only`): the step is returned to
///   `pending` and reclaimed by the next resume, which bumps `attempt` and `fencing_token` again.
///   Re-reading is safe by construction, so a crashed worker costs a retry rather than a run.
///
/// A run that already reached a terminal state is left alone: recovery only resolves steps that can
/// still affect a run, so a cancelled or finished run can never be reopened by a stray lease.
///
/// Returns the run ids whose header changed, so a caller can reload before responding.
pub(super) async fn recover_expired_leases(
    tx: &mut TenantTx<'_>,
    run_id: Option<Uuid>,
) -> Result<Vec<Uuid>, ApiError> {
    let affected: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE pipeline_run_steps AS s \
         SET status = 'outcome_unknown', error_summary = $2, lease_owner = NULL, \
             lease_expires_at = NULL, finished_at = now(), updated_at = now() \
         WHERE s.status = 'running' \
           AND (s.lease_expires_at IS NULL OR s.lease_expires_at < now()) \
           AND ($1::uuid IS NULL OR s.run_id = $1) \
           AND EXISTS (SELECT 1 FROM pipeline_runs r WHERE r.id = s.run_id \
                       AND r.status NOT IN ('succeeded', 'failed', 'cancelled')) \
           AND NOT (s.tool_id IS NULL AND s.tool_name NOT LIKE 'mcp:%') \
           AND NOT EXISTS (SELECT 1 FROM mcp_tools t \
                           WHERE t.id = s.tool_id AND t.capability_classification = 'read_only') \
         RETURNING s.run_id",
    )
    .bind(run_id)
    .bind(LEASE_EXPIRED_SUMMARY)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;

    // Everything still `running` with an expired lease is repeatable by construction.
    sqlx::query(
        "UPDATE pipeline_run_steps AS s \
         SET status = 'pending', lease_owner = NULL, lease_expires_at = NULL, updated_at = now() \
         WHERE s.status = 'running' \
           AND (s.lease_expires_at IS NULL OR s.lease_expires_at < now()) \
           AND ($1::uuid IS NULL OR s.run_id = $1) \
           AND EXISTS (SELECT 1 FROM pipeline_runs r WHERE r.id = s.run_id \
                       AND r.status NOT IN ('succeeded', 'failed', 'cancelled'))",
    )
    .bind(run_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;

    let changed: BTreeSet<Uuid> = affected.into_iter().collect();
    for id in &changed {
        sync_run(tx, *id, FAILED, Some(OUTCOME_UNKNOWN_RUN_SUMMARY)).await?;
    }
    Ok(changed.into_iter().collect())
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

#[cfg(test)]
mod tests {
    //! Live-PostgreSQL tests for the two writes that are not reachable over HTTP: the fenced
    //! completion and lease recovery. They skip when no database is configured.

    use agents_db::DbPool;
    use agents_kernel::{TenantId, UserId};
    use serde_json::json;

    use super::*;

    struct Store {
        pool: DbPool,
        tenant: TenantId,
        user: UserId,
    }

    /// One error type for a test that has to propagate both `sqlx` and `ApiError` failures.
    #[derive(Debug)]
    struct TestError(String);

    impl std::fmt::Display for TestError {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str(&self.0)
        }
    }

    impl std::error::Error for TestError {}

    impl From<sqlx::Error> for TestError {
        fn from(error: sqlx::Error) -> Self {
            Self(error.to_string())
        }
    }

    impl From<agents_db::DbError> for TestError {
        fn from(error: agents_db::DbError) -> Self {
            Self(error.to_string())
        }
    }

    impl From<ApiError> for TestError {
        fn from(error: ApiError) -> Self {
            Self(format!("{error:?}"))
        }
    }

    impl From<&str> for TestError {
        fn from(error: &str) -> Self {
            Self(error.to_owned())
        }
    }

    type TestResult<T = ()> = Result<T, TestError>;

    fn step(index: usize, name: &str, tool: &str) -> PipelineStepDto {
        PipelineStepDto {
            index: Some(u8::try_from(index).unwrap_or(u8::MAX)),
            name: name.to_owned(),
            tool_name: tool.to_owned(),
            requires_approval: None,
            schema_sha256: None,
            args_hash: None,
            server_id: None,
            tool_id: None,
            kb_ids: None,
            input_mapping: None,
        }
    }

    impl Store {
        async fn new() -> TestResult<Option<Self>> {
            let (Ok(migrator_url), Ok(app_url)) = (
                std::env::var("MIGRATOR_DATABASE_URL"),
                std::env::var("DATABASE_URL"),
            ) else {
                assert!(
                    std::env::var("CI").is_err(),
                    "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
                );
                return Ok(None);
            };
            let migrator = DbPool::connect(&migrator_url, 2).await?;
            migrator.migrate().await?;
            let pool = DbPool::connect(&app_url, 4).await?;
            let tenant = TenantId::new();
            let user = UserId::new();
            let slug = format!("store-{}", Uuid::now_v7().simple());
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Store tests')")
                .bind(tenant.as_uuid())
                .bind(&slug)
                .execute(migrator.raw_pool())
                .await?;
            sqlx::query(
                "INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Store User')",
            )
            .bind(user.as_uuid())
            .bind(format!("{}-{slug}@example.test", user.as_uuid()))
            .execute(migrator.raw_pool())
            .await?;
            Ok(Some(Self { pool, tenant, user }))
        }

        /// Creates a pipeline, its v1 snapshot, one run and one row per step.
        async fn run(
            &self,
            steps: &[PipelineStepDto],
            kb_scope_ids: Option<&[Uuid]>,
        ) -> TestResult<Uuid> {
            let pipeline_id = Uuid::now_v7();
            let run_id = Uuid::now_v7();
            let mut tx = self.pool.begin_tenant(self.tenant, Some(self.user)).await?;
            sqlx::query(
                "INSERT INTO pipelines \
                   (id, tenant_id, owner_user_id, name, description, steps_json) \
                 VALUES ($1, $2, $3, 'store pipeline', '', $4)",
            )
            .bind(pipeline_id)
            .bind(self.tenant.as_uuid())
            .bind(self.user.as_uuid())
            .bind(Jsonb(steps.to_vec()))
            .execute(tx.conn())
            .await?;
            ensure_version(&mut tx, pipeline_id, 1).await?;
            let pending: Vec<PipelineStepStateDto> = steps
                .iter()
                .enumerate()
                .map(|(index, _)| PipelineStepStateDto {
                    index: u8::try_from(index).unwrap_or(u8::MAX),
                    status: PENDING.to_owned(),
                    output: None,
                    invocation_id: None,
                    attempt: Some(0),
                    error: None,
                    output_withheld: None,
                })
                .collect();
            insert_run(
                &mut tx,
                run_id,
                pipeline_id,
                self.user.as_uuid(),
                1,
                PENDING,
                &pending,
                None,
                Some(&json!("seed")),
                kb_scope_ids,
                1,
            )
            .await?
            .ok_or("run was not inserted")?;
            insert_steps(&mut tx, run_id, steps).await?;
            tx.commit().await?;
            Ok(run_id)
        }

        async fn status(&self, run_id: Uuid) -> TestResult<(String, String, Option<Value>)> {
            let mut tx = self.pool.begin_tenant(self.tenant, Some(self.user)).await?;
            let row: (String, String, Option<Jsonb<Value>>) = sqlx::query_as(
                "SELECT r.status, s.status, s.output_json FROM pipeline_runs r \
                 JOIN pipeline_run_steps s ON s.run_id = r.id AND s.step_index = 0 \
                 WHERE r.id = $1",
            )
            .bind(run_id)
            .fetch_one(tx.conn())
            .await?;
            tx.commit().await?;
            Ok((row.0, row.1, row.2.map(|json| json.0)))
        }
    }

    fn lease_owner() -> Uuid {
        Uuid::now_v7()
    }

    #[tokio::test]
    async fn a_stale_fencing_token_cannot_complete_a_cancelled_run() -> TestResult {
        let Some(store) = Store::new().await? else {
            return Ok(());
        };
        let run_id = store.run(&[step(0, "write", "mcp:write_b")], None).await?;
        let mut tx = store
            .pool
            .begin_tenant(store.tenant, Some(store.user))
            .await?;
        let lease = claim_step(&mut tx, run_id, 0, lease_owner(), LEASE_SECONDS)
            .await?
            .ok_or("the step was not claimed")?;
        assert_eq!(lease.attempt, 1);
        assert_eq!(lease.fencing_token, 1);

        // A concurrent cancel, exactly as `cancel` writes it.
        sqlx::query(
            "UPDATE pipeline_run_steps SET status = 'cancelled', lease_owner = NULL, \
                 lease_expires_at = NULL WHERE run_id = $1 AND step_index = 0",
        )
        .bind(run_id)
        .execute(tx.conn())
        .await?;
        sqlx::query("UPDATE pipeline_runs SET status = 'cancelled' WHERE id = $1")
            .bind(run_id)
            .execute(tx.conn())
            .await?;

        // The late worker's fenced completion must affect zero rows.
        let applied = complete_step(
            &mut tx,
            run_id,
            0,
            lease,
            SUCCEEDED,
            None,
            Some(&json!("late-success")),
            None,
        )
        .await?;
        assert!(
            !applied,
            "a cancelled run must never accept a late completion"
        );
        tx.commit().await?;

        let (run_status, step_status, output) = store.status(run_id).await?;
        assert_eq!(run_status, "cancelled");
        assert_eq!(step_status, "cancelled");
        assert_eq!(output, None);
        Ok(())
    }

    #[tokio::test]
    async fn a_superseded_fencing_token_cannot_overwrite_the_newer_attempt() -> TestResult {
        let Some(store) = Store::new().await? else {
            return Ok(());
        };
        let run_id = store.run(&[step(0, "read", "mcp:read_a")], None).await?;
        let mut tx = store
            .pool
            .begin_tenant(store.tenant, Some(store.user))
            .await?;
        let stale = claim_step(&mut tx, run_id, 0, lease_owner(), LEASE_SECONDS)
            .await?
            .ok_or("the step was not claimed")?;
        // A second worker reclaimed the expired lease: new attempt, new fencing token.
        let reclaimed: (i32, i64) = sqlx::query_as(
            "UPDATE pipeline_run_steps \
             SET attempt = attempt + 1, fencing_token = fencing_token + 1, \
                 lease_owner = $2, lease_expires_at = now() + interval '60 seconds' \
             WHERE run_id = $1 AND step_index = 0 RETURNING attempt, fencing_token",
        )
        .bind(run_id)
        .bind(lease_owner())
        .fetch_one(tx.conn())
        .await?;
        let current = Lease {
            attempt: reclaimed.0,
            fencing_token: reclaimed.1,
        };
        let stale_applied = complete_step(
            &mut tx,
            run_id,
            0,
            stale,
            FAILED,
            None,
            None,
            Some("stale worker"),
        )
        .await?;
        assert!(!stale_applied, "the superseded attempt must be fenced out");
        let current_applied = complete_step(
            &mut tx,
            run_id,
            0,
            current,
            SUCCEEDED,
            None,
            Some(&json!("fresh")),
            None,
        )
        .await?;
        assert!(
            current_applied,
            "the current attempt must be able to complete"
        );
        tx.commit().await?;
        let (run_status, step_status, output) = store.status(run_id).await?;
        assert_eq!(run_status, PENDING);
        assert_eq!(step_status, SUCCEEDED);
        assert_eq!(output, Some(json!("fresh")));
        Ok(())
    }

    #[tokio::test]
    async fn expired_leases_fail_side_effects_and_reclaim_pure_steps() -> TestResult {
        let Some(store) = Store::new().await? else {
            return Ok(());
        };
        let run_id = store
            .run(
                &[step(0, "write", "mcp:write_b"), step(1, "echo", "echo")],
                None,
            )
            .await?;
        let mut tx = store
            .pool
            .begin_tenant(store.tenant, Some(store.user))
            .await?;
        for index in [0, 1] {
            claim_step(&mut tx, run_id, index, lease_owner(), LEASE_SECONDS)
                .await?
                .ok_or("step was not claimed")?;
        }
        sqlx::query(
            "UPDATE pipeline_run_steps SET lease_expires_at = now() - interval '5 minutes' \
             WHERE run_id = $1",
        )
        .bind(run_id)
        .execute(tx.conn())
        .await?;
        let changed = recover_expired_leases(&mut tx, Some(run_id)).await?;
        assert_eq!(changed, vec![run_id]);
        tx.commit().await?;

        let mut tx = store
            .pool
            .begin_tenant(store.tenant, Some(store.user))
            .await?;
        let rows: Vec<(i32, String)> = sqlx::query_as(
            "SELECT step_index, status FROM pipeline_run_steps WHERE run_id = $1 \
             ORDER BY step_index",
        )
        .bind(run_id)
        .fetch_all(tx.conn())
        .await?;
        let run: (String, Option<String>) =
            sqlx::query_as("SELECT status, error_summary FROM pipeline_runs WHERE id = $1")
                .bind(run_id)
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;

        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows.first().map(|(_, status)| status.as_str()),
            Some(OUTCOME_UNKNOWN)
        );
        assert_eq!(
            rows.get(1).map(|(_, status)| status.as_str()),
            Some(PENDING)
        );
        assert_eq!(run.0, FAILED);
        assert_eq!(run.1.as_deref(), Some(OUTCOME_UNKNOWN_RUN_SUMMARY));
        Ok(())
    }

    #[tokio::test]
    async fn a_restricted_run_keeps_an_empty_kb_scope_and_a_missing_snapshot_fails() -> TestResult {
        let Some(store) = Store::new().await? else {
            return Ok(());
        };
        let empty: [Uuid; 0] = [];
        let run_id = store
            .run(&[step(0, "search", "kb_search")], Some(&empty))
            .await?;
        let mut tx = store
            .pool
            .begin_tenant(store.tenant, Some(store.user))
            .await?;
        let run = load_run(&mut tx, run_id).await?.ok_or("missing run")?;
        // `Some(vec![])` — restricted to zero KBs — must survive a reload, not become `None`.
        assert_eq!(run.kb_narrowing(), Some(Vec::new()));
        let unrestricted = store.run(&[step(0, "search", "kb_search")], None).await?;
        let reloaded = load_run(&mut tx, unrestricted)
            .await?
            .ok_or("missing run")?;
        assert_eq!(reloaded.kb_narrowing(), None);

        sqlx::query("DELETE FROM pipeline_versions WHERE pipeline_id = $1 AND version = 1")
            .bind(run.pipeline_id)
            .execute(tx.conn())
            .await?;
        let error = pinned_steps(&mut tx, run.pipeline_id, 1)
            .await
            .err()
            .ok_or("a missing snapshot must fail")?;
        assert_eq!(error.code, ErrorCode::Internal);
        tx.commit().await?;
        Ok(())
    }
}
