//! Durable MCP consent (`mcp_invocations`) and direct sealed execution.
//!
//! Every approval-gated MCP call leaves a durable row instead of a fire-and-forget prompt, so the
//! consent survives a page reload, an expiring chat stream, and a second device. Decisions are
//! idempotent, conflict-safe, and revision-aware (`expectedRevision`).
//!
//! One decision produces exactly ONE spendable authorization. The row itself is the authorization:
//! `pending` → `approved`/`ready` → (atomic claim: `running` + `consumed_at`) → `completed` or
//! `failed`. There is no second, parallel approval record to double-spend.
//!
//! The exact effective arguments are sealed (`args_sealed_envelope`) when the consent is created,
//! so an approved call can be executed directly from the request id without replaying an untrusted
//! model turn — and without the client ever seeing the raw arguments.

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, UserId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::pipeline_sources::{SOURCE_LOST, lost_origins};
use crate::AppState;
use crate::http::request_id;
use crate::oauth_config::{open_stored_secret, seal_stored_secret};
use crate::routes_kb_mcp::agent_binding::{AgentBinding, check_agent_binding};
use crate::routes_kb_mcp::mcp_policy::{evaluate_dispatch_policy, load_live_tool_state};
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal, next_cursor, page_limit};
use crate::routes_workspace::mcp_dispatch::argument_hash;
use crate::routes_workspace::mcp_execute::{execute_prepared_call, prepare_arguments};

/// Consent expires after ten minutes: long enough to switch devices, short enough that an
/// abandoned request cannot be approved days later against a stale security revision.
const INVOCATION_TTL_SECONDS: i64 = 600;
const PREVIEW_STRING_LIMIT: usize = 120;
/// Table name bound into the AES-GCM AAD for sealed invocation arguments.
const INVOCATION_TABLE: &str = "mcp_invocations";

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpInvocationDto {
    pub id: Uuid,
    pub server_id: Uuid,
    pub server_name: String,
    pub tool_id: Uuid,
    pub tool_name: String,
    pub origin_kind: String,
    pub origin_call_id: String,
    pub security_revision: i64,
    pub approved_schema_sha256: String,
    pub args_preview: Value,
    pub decision: String,
    pub execution_state: String,
    pub expires_at: String,
    #[serde(default)]
    pub decided_at: Option<String>,
    #[serde(default)]
    pub executed_at: Option<String>,
    #[serde(default)]
    pub result_summary: Option<String>,
    #[serde(default)]
    pub output: Option<Value>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpInvocationsPage {
    pub data: Vec<McpInvocationDto>,
    pub next_cursor: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpDecisionRequest {
    pub decision: String,
    #[serde(default)]
    pub expected_revision: Option<i64>,
    /// Approve and execute in one round trip, so a one-click approval does not need a second
    /// model turn (or a client-side "Proceed" message) to actually run the tool.
    #[serde(default)]
    pub execute: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpExecuteRequest {
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InvocationQuery {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    cursor: Option<Uuid>,
    #[serde(default)]
    limit: Option<i64>,
}

#[derive(Debug, sqlx::FromRow)]
struct InvocationRow {
    id: Uuid,
    server_id: Uuid,
    server_name: String,
    tool_id: Uuid,
    tool_name: String,
    origin_kind: String,
    origin_call_id: String,
    security_revision: i64,
    approved_schema_sha256: String,
    args_preview_json: Value,
    decision: String,
    execution_state: String,
    expires_at: DateTime<Utc>,
    decided_at: Option<DateTime<Utc>>,
    executed_at: Option<DateTime<Utc>>,
    result_summary: Option<String>,
    output_json: Option<Value>,
    tool_call_id: Option<String>,
    created_at: DateTime<Utc>,
}

/// `origin_kind` of a call that a pipeline step makes; its origin is `{run_id}:{step_index}`.
pub(crate) const PIPELINE_ORIGIN: &str = "pipeline";

const INVOCATION_SELECT: &str = "SELECT i.id, i.server_id, s.name AS server_name, i.tool_id, \
     i.tool_name, i.origin_kind, i.origin_call_id, i.security_revision, i.approved_schema_sha256, \
     i.args_preview_json, i.decision, i.execution_state, i.expires_at, i.decided_at, \
     i.executed_at, i.result_summary, i.output_json, i.tool_call_id, i.created_at \
     FROM mcp_invocations i \
     JOIN mcp_servers s ON s.tenant_id = i.tenant_id AND s.id = i.server_id";

/// Takes back the arguments and the result of a pipeline's call that was made from a source the
/// person can no longer read.
async fn settled(
    tx: &mut TenantTx<'_>,
    user: UserId,
    rows: Vec<InvocationRow>,
) -> Result<Vec<McpInvocationDto>, ApiError> {
    let origins = rows
        .iter()
        .filter(|row| row.origin_kind == PIPELINE_ORIGIN)
        .map(|row| row.origin_call_id.as_str());
    let lost = lost_origins(tx, user, origins).await?;
    let lost: Vec<bool> = rows
        .iter()
        .map(|row| lost.contains(row.origin_call_id.as_str()))
        .collect();
    let mut shown = Vec::with_capacity(rows.len());
    for (row, is_lost) in rows.into_iter().zip(lost) {
        let mut dto = invocation_dto(row);
        if is_lost {
            dto.args_preview = Value::Null;
            dto.result_summary = None;
            dto.output = None;
        }
        shown.push(dto);
    }
    Ok(shown)
}

async fn settled_one(
    tx: &mut TenantTx<'_>,
    user: UserId,
    row: InvocationRow,
) -> Result<McpInvocationDto, ApiError> {
    settled(tx, user, vec![row])
        .await?
        .pop()
        .ok_or_else(internal)
}

fn invocation_dto(row: InvocationRow) -> McpInvocationDto {
    McpInvocationDto {
        id: row.id,
        server_id: row.server_id,
        server_name: row.server_name,
        tool_id: row.tool_id,
        tool_name: row.tool_name,
        origin_kind: row.origin_kind,
        origin_call_id: row.origin_call_id,
        security_revision: row.security_revision,
        approved_schema_sha256: row.approved_schema_sha256,
        args_preview: row.args_preview_json,
        decision: row.decision,
        execution_state: row.execution_state,
        expires_at: format_iso_utc(row.expires_at),
        decided_at: row.decided_at.map(format_iso_utc),
        executed_at: row.executed_at.map(format_iso_utc),
        result_summary: row.result_summary,
        output: row.output_json,
        tool_call_id: row.tool_call_id,
        created_at: format_iso_utc(row.created_at),
    }
}

/// Builds a redacted, size-bounded preview of effective arguments for the consent UI.
#[must_use]
pub(crate) fn redact_args_preview(args: &Value) -> Value {
    fn redact(value: &Value, depth: usize) -> Value {
        if depth > 3 {
            return Value::String("<nested>".to_owned());
        }
        match value {
            Value::String(text) => {
                let clipped: String = text.chars().take(PREVIEW_STRING_LIMIT).collect();
                Value::String(clipped)
            }
            Value::Array(items) => {
                let mut out = Vec::with_capacity(items.len().min(16));
                for item in items.iter().take(16) {
                    out.push(redact(item, depth + 1));
                }
                Value::Array(out)
            }
            Value::Object(map) => {
                let mut out = Map::new();
                for (key, item) in map {
                    let lower = key.to_ascii_lowercase();
                    if [
                        "token",
                        "secret",
                        "password",
                        "api_key",
                        "apikey",
                        "authorization",
                    ]
                    .iter()
                    .any(|needle| lower.contains(needle))
                    {
                        out.insert(key.clone(), Value::String("<redacted>".to_owned()));
                    } else {
                        out.insert(key.clone(), redact(item, depth + 1));
                    }
                }
                Value::Object(out)
            }
            other => other.clone(),
        }
    }
    redact(args, 0)
}

/// Seals the exact prepared arguments for one invocation row.
///
/// # Errors
/// Returns an internal error when the payload cannot be serialized or sealed; a consent row is
/// never created without the arguments it is supposed to authorize.
pub(crate) fn seal_pending_args(
    state: &AppState,
    tenant: agents_kernel::TenantId,
    invocation_id: Uuid,
    prepared_args: &Value,
) -> Result<Value, ApiError> {
    let plaintext = serde_json::to_string(prepared_args).map_err(|_| internal())?;
    seal_stored_secret(
        "mcp",
        state.preview_signing_secret.as_deref(),
        tenant,
        INVOCATION_TABLE,
        &invocation_id.to_string(),
        &plaintext,
    )
    .map_err(|_| internal())
}

fn open_pending_args(
    state: &AppState,
    tenant: agents_kernel::TenantId,
    invocation_id: Uuid,
    stored: &Value,
) -> Option<Value> {
    let plaintext = open_stored_secret(
        "mcp",
        state.preview_signing_secret.as_deref(),
        tenant,
        INVOCATION_TABLE,
        &invocation_id.to_string(),
        stored,
    )?;
    serde_json::from_str(&plaintext).ok()
}

/// Everything needed to persist one pending invocation.
pub(crate) struct PendingInvocation<'a> {
    pub invocation_id: Uuid,
    pub server_id: Uuid,
    pub tool_id: Uuid,
    pub tool_name: &'a str,
    pub origin_kind: &'a str,
    pub origin_call_id: &'a str,
    pub security_revision: i64,
    pub approved_schema_sha256: &'a str,
    pub jcs_args_hash: &'a str,
    pub args_preview: Value,
    pub args_sealed_envelope: Option<Value>,
    pub agent: Option<AgentBinding>,
}

/// Identity of one pending consent as stored, returned to the caller for the consent UI.
pub(crate) struct PendingInvocationRef {
    pub id: Uuid,
    pub security_revision: i64,
}

/// Records (or reuses) the durable pending consent row for one origin event.
///
/// The `UNIQUE (tenant_id, origin_kind, origin_call_id)` constraint makes retries idempotent: a
/// second dispatch of the same call returns the existing row instead of duplicating the prompt.
pub(crate) async fn ensure_pending_invocation(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    invocation: PendingInvocation<'_>,
) -> Result<PendingInvocationRef, ApiError> {
    let now = Utc::now();
    let expires_at = now + TimeDelta::seconds(INVOCATION_TTL_SECONDS);
    let inserted: Option<(Uuid, i64)> = sqlx::query_as(
        "INSERT INTO mcp_invocations \
           (id, tenant_id, actor_user_id, server_id, tool_id, tool_name, origin_kind, \
            origin_call_id, security_revision, approved_schema_sha256, jcs_args_hash, \
            args_preview_json, args_sealed_envelope, decision, execution_state, expires_at, \
            agent_id, agent_detached_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 'pending', \
                 'awaiting_decision', $14, $15, $16) \
         ON CONFLICT (tenant_id, origin_kind, origin_call_id) DO NOTHING \
         RETURNING id, security_revision",
    )
    .bind(invocation.invocation_id)
    .bind(tx.tenant_id().as_uuid())
    .bind(actor.as_uuid())
    .bind(invocation.server_id)
    .bind(invocation.tool_id)
    .bind(invocation.tool_name)
    .bind(invocation.origin_kind)
    .bind(invocation.origin_call_id)
    .bind(invocation.security_revision)
    .bind(invocation.approved_schema_sha256)
    .bind(invocation.jcs_args_hash)
    .bind(&invocation.args_preview)
    .bind(invocation.args_sealed_envelope.as_ref())
    .bind(expires_at)
    .bind(invocation.agent.map(|agent| agent.agent_id))
    .bind(invocation.agent.and_then(|agent| agent.detached_at))
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let (id, security_revision) = match inserted {
        Some(row) => row,
        None => sqlx::query_as(
            "SELECT id, security_revision FROM mcp_invocations \
             WHERE tenant_id = $1 AND origin_kind = $2 AND origin_call_id = $3",
        )
        .bind(tx.tenant_id().as_uuid())
        .bind(invocation.origin_kind)
        .bind(invocation.origin_call_id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?,
    };
    Ok(PendingInvocationRef {
        id,
        security_revision,
    })
}

/// Everything one durable consent is bound to. Any difference means "not this consent".
pub(crate) struct InvocationBinding<'a> {
    /// Present only when executing one specific request id (direct sealed execution).
    pub invocation_id: Option<Uuid>,
    pub origin_kind: &'a str,
    pub origin_call_id: &'a str,
    pub server_id: Uuid,
    pub tool_id: Uuid,
    pub tool_name: &'a str,
    pub approved_schema_sha256: &'a str,
    pub jcs_args_hash: &'a str,
    pub security_revision: i64,
}

/// Atomically claims one already-approved durable invocation that matches this exact call.
///
/// The `UPDATE … WHERE decision = 'approved' AND execution_state = 'ready' AND consumed_at IS NULL`
/// is the spend: two concurrent retries can never both run the tool, and a consent approved for
/// another origin event, another revision, another schema, or other arguments never matches.
pub(crate) async fn consume_approved_invocation(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    binding: &InvocationBinding<'_>,
) -> Result<Option<Uuid>, ApiError> {
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "UPDATE mcp_invocations SET execution_state = 'running', consumed_at = now() \
         WHERE id = ( \
             SELECT id FROM mcp_invocations \
             WHERE tenant_id = $1 AND actor_user_id = $2 AND server_id = $3 AND tool_id = $4 \
               AND tool_name = $5 AND approved_schema_sha256 = $6 AND jcs_args_hash = $7 \
               AND security_revision = $8 AND origin_kind = $9 AND origin_call_id = $10 \
               AND ($11::uuid IS NULL OR id = $11) \
               AND decision = 'approved' AND execution_state = 'ready' \
               AND consumed_at IS NULL AND expires_at > now() \
             ORDER BY created_at DESC LIMIT 1 FOR UPDATE SKIP LOCKED) \
         RETURNING id",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(actor.as_uuid())
    .bind(binding.server_id)
    .bind(binding.tool_id)
    .bind(binding.tool_name)
    .bind(binding.approved_schema_sha256)
    .bind(binding.jcs_args_hash)
    .bind(binding.security_revision)
    .bind(binding.origin_kind)
    .bind(binding.origin_call_id)
    .bind(binding.invocation_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(claimed)
}

/// Persists the terminal state of one invocation after its outbound call returned.
pub(crate) async fn finish_invocation(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    invocation_id: Uuid,
    ok: bool,
    summary: &str,
    payload: &Value,
) {
    if invocation_id.is_nil() {
        return;
    }
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return;
    };
    let _ = sqlx::query(
        "UPDATE mcp_invocations SET execution_state = $2, executed_at = now(), \
             result_summary = $3, output_json = $4 \
         WHERE tenant_id = $5 AND id = $1 AND execution_state = 'running'",
    )
    .bind(invocation_id)
    .bind(if ok { "completed" } else { "failed" })
    .bind(summary)
    .bind(payload)
    .bind(principal.tenant_id.as_uuid())
    .execute(tx.conn())
    .await;
    // Best effort on purpose: if this write fails the row stays `running`, which is the fail-safe
    // direction — a spent consent that can never be executed again.
    let _ = tx.commit().await;
}

/// A consent nobody will be asked for any more.
#[derive(Clone, Copy)]
pub(crate) enum AbandonedRequest {
    Invocation(Uuid),
    /// Every step of this pipeline run; its steps use `{run_id}:{step_index}` as their origin.
    PipelineRun(Uuid),
}

/// Takes back a consent that is still waiting. One the person has decided on stands.
pub(crate) async fn withdraw_pending(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    request: AbandonedRequest,
) -> Result<(), ApiError> {
    let (invocation, pipeline_run) = match request {
        AbandonedRequest::Invocation(id) => (Some(id), None),
        AbandonedRequest::PipelineRun(id) => (None, Some(id.to_string())),
    };
    let mut tx = tenant_tx(state, principal).await?;
    sqlx::query(
        "UPDATE mcp_invocations \
         SET decision = 'expired', execution_state = 'denied', decided_at = now() \
         WHERE actor_user_id = $1 AND decision = 'pending' \
           AND (id = $2 \
                OR (origin_kind = 'pipeline' AND split_part(origin_call_id, ':', 1) = $3))",
    )
    .bind(principal.user_id.as_uuid())
    .bind(invocation)
    .bind(pipeline_run)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    tx.commit().await.map_err(|_| internal())
}

async fn load_invocation(
    tx: &mut TenantTx<'_>,
    id: Uuid,
) -> Result<Option<InvocationRow>, ApiError> {
    let sql = format!("{INVOCATION_SELECT} WHERE i.id = $1");
    sqlx::query_as(&sql)
        .bind(id)
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())
}

// -----------------------------------------------------------------------------
// Handlers
// -----------------------------------------------------------------------------

#[utoipa::path(
    get, path = "/v1/mcp/requests", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("state" = Option<String>, Query), ("cursor" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = McpInvocationsPage), (status = 401))
)]
async fn list_requests(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<InvocationQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let only_pending = match query.state.as_deref() {
            None | Some("all") => false,
            Some("pending") => true,
            Some(_) => return Err(ApiError::new(ErrorCode::InvalidRequest)),
        };
        let limit = page_limit(query.limit);
        let mut tx = tenant_tx(&state, &principal).await?;
        let sql = format!(
            "{INVOCATION_SELECT} WHERE i.actor_user_id = $1 \
             AND ($2::uuid IS NULL OR i.id < $2) \
             AND (NOT $3 OR i.decision = 'pending') \
             ORDER BY i.id DESC LIMIT $4"
        );
        let rows: Vec<InvocationRow> = sqlx::query_as(&sql)
            .bind(principal.user_id.as_uuid())
            .bind(query.cursor)
            .bind(only_pending)
            .bind(limit)
            .fetch_all(tx.conn())
            .await
            .map_err(|_| internal())?;
        let next_cursor = next_cursor(&rows, |row| row.id, limit);
        let data = settled(&mut tx, principal.user_id, rows).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(McpInvocationsPage { data, next_cursor }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/mcp/requests/{id}", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    responses((status = 200, body = McpInvocationDto), (status = 401), (status = 404))
)]
async fn get_request(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let sql = format!("{INVOCATION_SELECT} WHERE i.id = $1 AND i.actor_user_id = $2");
        let row: Option<InvocationRow> = sqlx::query_as(&sql)
            .bind(id)
            .bind(principal.user_id.as_uuid())
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
        let row = row.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let shown = settled_one(&mut tx, principal.user_id, row).await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(shown).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/mcp/requests/{id}/decision", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = McpDecisionRequest,
    responses(
        (status = 200, body = McpInvocationDto),
        (status = 400), (status = 401), (status = 404), (status = 409)
    )
)]
async fn decide_request(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<McpDecisionRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if !matches!(body.decision.as_str(), "approved" | "denied") {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let decided = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let decided = decide_in_transaction(&mut tx, &principal, id, &body).await?;
            tx.commit().await.map_err(|_| internal())?;
            decided
        };
        if body.execute == Some(true) && body.decision == "approved" {
            let executed =
                execute_approved_invocation(&state, &principal, id, body.expected_revision).await?;
            return Ok(Json(executed).into_response());
        }
        Ok(Json(decided).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

async fn decide_in_transaction(
    tx: &mut TenantTx<'_>,
    principal: &agents_auth::sessions::Principal,
    id: Uuid,
    body: &McpDecisionRequest,
) -> Result<McpInvocationDto, ApiError> {
    #[derive(Debug, sqlx::FromRow)]
    struct DecisionRow {
        server_id: Uuid,
        tool_name: String,
        security_revision: i64,
        decision: String,
        expires_at: DateTime<Utc>,
    }
    let row: Option<DecisionRow> = sqlx::query_as(
        "SELECT server_id, tool_name, security_revision, decision, expires_at \
         FROM mcp_invocations WHERE id = $1 AND actor_user_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some(row) = row else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    if let Some(expected) = body.expected_revision
        && expected != row.security_revision
    {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    if row.decision != "pending" {
        if row.decision != body.decision {
            return Err(ApiError::new(ErrorCode::Conflict));
        }
        // Idempotent replay: return the current state rather than conflicting.
        let current = load_invocation(tx, id)
            .await?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        return settled_one(tx, principal.user_id, current).await;
    }
    if row.expires_at <= Utc::now() {
        sqlx::query(
            "UPDATE mcp_invocations SET decision = 'expired', execution_state = 'denied', \
                 decided_at = now() WHERE id = $1 AND decision = 'pending'",
        )
        .bind(id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        return Err(ApiError::new(ErrorCode::Conflict));
    }

    let (next_execution, action) = if body.decision == "approved" {
        ("ready", "mcp.invocation.approved")
    } else {
        ("denied", "mcp.invocation.denied")
    };
    // The single authorization is this row. Nothing else is minted, so one decision can never be
    // spent twice through two different records.
    sqlx::query(
        "UPDATE mcp_invocations SET decision = $2, execution_state = $3, decided_at = now() \
         WHERE id = $1 AND decision = 'pending'",
    )
    .bind(id)
    .bind(&body.decision)
    .bind(next_execution)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(principal.user_id),
            action: action.to_owned(),
            resource_kind: "mcp_server".to_owned(),
            resource_id: Some(row.server_id),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata: json!({
                "invocationId": id,
                "toolName": row.tool_name,
                "decision": body.decision,
                "securityRevision": row.security_revision,
                "execute": body.execute.unwrap_or(false),
            }),
        },
    )
    .await
    .map_err(|_| internal())?;
    let updated = load_invocation(tx, id)
        .await?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    settled_one(tx, principal.user_id, updated).await
}

#[utoipa::path(
    post, path = "/v1/mcp/requests/{id}/execute", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = McpExecuteRequest,
    responses(
        (status = 200, body = McpInvocationDto),
        (status = 400), (status = 401), (status = 403), (status = 404), (status = 409)
    )
)]
async fn execute_request(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Option<Json<McpExecuteRequest>>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let body = body.map(|Json(value)| value).unwrap_or_default();
        let executed =
            execute_approved_invocation(&state, &principal, id, body.expected_revision).await?;
        Ok(Json(executed).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// Executes one already-approved invocation from its sealed arguments.
///
/// The claim (`running` + `consumed_at`) commits BEFORE any outbound I/O, so two concurrent
/// executes of the same request id can never both reach the vendor, and a crash mid-call leaves a
/// consumed consent rather than a reusable one.
async fn execute_approved_invocation(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    invocation_id: Uuid,
    expected_revision: Option<i64>,
) -> Result<McpInvocationDto, ApiError> {
    #[derive(Debug, sqlx::FromRow)]
    struct ExecuteRow {
        server_id: Uuid,
        tool_id: Uuid,
        security_revision: i64,
        decision: String,
        execution_state: String,
        consumed_at: Option<DateTime<Utc>>,
        expires_at: DateTime<Utc>,
        jcs_args_hash: String,
        args_sealed_envelope: Option<Value>,
        agent_id: Option<Uuid>,
        agent_detached_at: Option<DateTime<Utc>>,
        origin_kind: String,
        origin_call_id: String,
    }
    let row = {
        let mut tx = tenant_tx(state, principal).await?;
        let row: Option<ExecuteRow> = sqlx::query_as(
            "SELECT server_id, tool_id, security_revision, decision, execution_state, \
                    consumed_at, expires_at, jcs_args_hash, args_sealed_envelope, agent_id, \
                    agent_detached_at, origin_kind, origin_call_id \
             FROM mcp_invocations WHERE id = $1 AND actor_user_id = $2",
        )
        .bind(invocation_id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        row.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?
    };
    if let Some(expected) = expected_revision
        && expected != row.security_revision
    {
        return Err(ApiError::new(ErrorCode::Conflict));
    }
    if row.decision != "approved" {
        return Err(ApiError::new(ErrorCode::Conflict)
            .message("the request is not approved; decide it first"));
    }
    if row.execution_state != "ready" || row.consumed_at.is_some() {
        return Err(
            ApiError::new(ErrorCode::Conflict).message("this approval has already been executed")
        );
    }
    if row.expires_at <= Utc::now() {
        return Err(ApiError::new(ErrorCode::Conflict).message("the approval has expired"));
    }
    let Some(sealed) = row.args_sealed_envelope.as_ref() else {
        return Err(ApiError::new(ErrorCode::Conflict)
            .message("this approval carries no sealed arguments; request it again"));
    };
    let sealed_args = open_pending_args(state, principal.tenant_id, invocation_id, sealed)
        .ok_or_else(|| {
            ApiError::new(ErrorCode::Conflict).message("sealed arguments cannot be opened")
        })?;

    let agent = row.agent_id.map(|agent_id| AgentBinding {
        agent_id,
        detached_at: row.agent_detached_at,
    });
    let pipeline_step = (row.origin_kind == PIPELINE_ORIGIN).then_some(row.origin_call_id.as_str());
    let (live, refused) = {
        let mut tx = tenant_tx(state, principal).await?;
        let loaded =
            load_live_tool_state(&mut tx, principal.user_id, row.server_id, row.tool_id).await?;
        // The approval says yes to the call, not to passing on what the person can no longer read.
        if !lost_origins(&mut tx, principal.user_id, pipeline_step.into_iter())
            .await?
            .is_empty()
        {
            return Err(ApiError::new(ErrorCode::Conflict).message(SOURCE_LOST));
        }
        // Nor to an agent that no longer has the server.
        let refused = match agent {
            Some(agent) => check_agent_binding(&mut tx, agent, row.server_id, row.tool_id)
                .await?
                .err(),
            None => None,
        };
        tx.commit().await.map_err(|_| internal())?;
        (
            loaded.ok_or_else(|| ApiError::new(ErrorCode::NotFound))?,
            refused,
        )
    };
    if live.security_revision != row.security_revision {
        return Err(ApiError::new(ErrorCode::Conflict)
            .message("the server security revision changed; a fresh approval is required"));
    }
    if let Some(refusal) = evaluate_dispatch_policy(&live).or(refused) {
        return Err(ApiError::new(ErrorCode::PermissionDenied)
            .message(format!("{}: {}", refusal.code, refusal.message)));
    }
    // Re-validate the sealed arguments against the CURRENT live schema, not the one that was
    // approved: a schema change between approval and execution must not be executed blindly.
    let prepared = prepare_arguments(&live, &sealed_args)
        .map_err(|err| ApiError::new(ErrorCode::Conflict).message(err.to_string()))?;
    if argument_hash(&prepared) != row.jcs_args_hash {
        return Err(ApiError::new(ErrorCode::Conflict)
            .message("the sealed arguments no longer match the approved digest"));
    }

    let claimed = {
        let mut tx = tenant_tx(state, principal).await?;
        let claimed: Option<Uuid> = sqlx::query_scalar(
            "UPDATE mcp_invocations SET execution_state = 'running', consumed_at = now() \
             WHERE tenant_id = $1 AND id = $2 AND actor_user_id = $3 \
               AND decision = 'approved' AND execution_state = 'ready' AND consumed_at IS NULL \
             RETURNING id",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(invocation_id)
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        claimed
    };
    if claimed.is_none() {
        return Err(
            ApiError::new(ErrorCode::Conflict).message("this approval has already been executed")
        );
    }

    let outcome = execute_prepared_call(
        state,
        principal,
        &live,
        prepared,
        agent,
        true,
        pipeline_step,
    )
    .await;
    finish_invocation(
        state,
        principal,
        invocation_id,
        outcome.ok,
        &outcome.summary,
        &outcome.payload,
    )
    .await;

    let mut tx = tenant_tx(state, principal).await?;
    let updated = load_invocation(&mut tx, invocation_id)
        .await?
        .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
    let shown = settled_one(&mut tx, principal.user_id, updated).await?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(shown)
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_requests))
        .routes(routes!(get_request))
        .routes(routes!(decide_request))
        .routes(routes!(execute_request))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_redacts_secret_keys_and_clips_long_strings() {
        let preview = redact_args_preview(&json!({
            "query": "a".repeat(400),
            "apiKey": "sk-live-secret",
            "nested": { "refreshToken": "rt-1", "ok": true }
        }));
        assert_eq!(
            preview.get("apiKey").and_then(Value::as_str),
            Some("<redacted>")
        );
        let query = preview.get("query").and_then(Value::as_str).unwrap_or("");
        assert_eq!(query.chars().count(), PREVIEW_STRING_LIMIT);
        assert_eq!(
            preview
                .pointer("/nested/refreshToken")
                .and_then(Value::as_str),
            Some("<redacted>")
        );
        assert_eq!(
            preview.pointer("/nested/ok").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn preview_keeps_scalars_and_caps_array_length() {
        let preview = redact_args_preview(&json!({
            "items": (0..40).collect::<Vec<i64>>(),
            "count": 3
        }));
        assert_eq!(
            preview.get("items").and_then(Value::as_array).map(Vec::len),
            Some(16)
        );
        assert_eq!(preview.get("count").and_then(Value::as_i64), Some(3));
    }
}
