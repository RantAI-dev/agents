//! Durable MCP approval requests (`mcp_invocations`) and the Tool Playground preview.
//!
//! Every approval-gated MCP call leaves a durable row instead of a fire-and-forget prompt, so the
//! consent survives a page reload, an expiring chat stream, and a second device. Decisions are
//! idempotent, conflict-safe, and revision-aware (`expectedRevision`), and approving one call also
//! mints the legacy single-use `mcp_approvals` row so an existing chat retry keeps working.

use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::AccessLevel;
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

use super::mcp_grants::require_mcp_access;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal, next_cursor, page_limit};
use crate::routes_workspace::mcp_dispatch::{AuthorizedMcpTool, dispatch_mcp_tool_for_origin};

/// Consent expires after ten minutes: long enough to switch devices, short enough that an
/// abandoned request cannot be approved days later against a stale security revision.
const INVOCATION_TTL_SECONDS: i64 = 600;
const PREVIEW_STRING_LIMIT: usize = 120;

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
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpPreviewRequest {
    #[serde(default)]
    pub args: Value,
    #[serde(default)]
    pub execute: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct McpPreviewResponse {
    pub valid: bool,
    pub prepared_args: Value,
    pub schema_hash: String,
    pub approval_required: bool,
    pub effective_credential_mode: String,
    pub executed: bool,
    #[serde(default)]
    pub output: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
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
    created_at: DateTime<Utc>,
}

const INVOCATION_SELECT: &str = "SELECT i.id, i.server_id, s.name AS server_name, i.tool_id, \
     i.tool_name, i.origin_kind, i.origin_call_id, i.security_revision, i.approved_schema_sha256, \
     i.args_preview_json, i.decision, i.execution_state, i.expires_at, i.decided_at, \
     i.executed_at, i.result_summary, i.created_at \
     FROM mcp_invocations i \
     JOIN mcp_servers s ON s.tenant_id = i.tenant_id AND s.id = i.server_id";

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

/// Records (or reuses) the durable pending consent row for one origin event.
///
/// The `UNIQUE (tenant_id, origin_kind, origin_call_id)` constraint makes retries idempotent: a
/// second dispatch of the same call returns the existing row instead of duplicating the prompt.
pub(crate) async fn ensure_pending_invocation(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    invocation: PendingInvocation<'_>,
) -> Result<(Uuid, i64), ApiError> {
    let now = Utc::now();
    let expires_at = now + TimeDelta::seconds(INVOCATION_TTL_SECONDS);
    let inserted: Option<(Uuid, i64)> = sqlx::query_as(
        "INSERT INTO mcp_invocations \
           (id, tenant_id, actor_user_id, server_id, tool_id, tool_name, origin_kind, \
            origin_call_id, security_revision, approved_schema_sha256, jcs_args_hash, \
            args_preview_json, decision, execution_state, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 'pending', \
                 'awaiting_decision', $13) \
         ON CONFLICT (tenant_id, origin_kind, origin_call_id) DO NOTHING \
         RETURNING id, security_revision",
    )
    .bind(Uuid::now_v7())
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
    .bind(expires_at)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if let Some(row) = inserted {
        return Ok(row);
    }
    sqlx::query_as(
        "SELECT id, security_revision FROM mcp_invocations \
         WHERE tenant_id = $1 AND origin_kind = $2 AND origin_call_id = $3",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(invocation.origin_kind)
    .bind(invocation.origin_call_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())
}

/// Everything needed to persist one pending invocation.
pub(crate) struct PendingInvocation<'a> {
    pub server_id: Uuid,
    pub tool_id: Uuid,
    pub tool_name: &'a str,
    pub origin_kind: &'a str,
    pub origin_call_id: &'a str,
    pub security_revision: i64,
    pub approved_schema_sha256: &'a str,
    pub jcs_args_hash: &'a str,
    pub args_preview: Value,
}

/// Claims one already-approved durable invocation that matches this exact call.
///
/// The UPDATE is atomic (`decision = 'approved'` → `running`), so two concurrent retries can never
/// both spend the same consent. Returns `false` when nothing matches, in which case the caller
/// falls back to a legacy single-use approval or asks again.
pub(crate) async fn consume_approved_invocation(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    server_id: Uuid,
    tool_name: &str,
    approved_schema_sha256: &str,
    jcs_args_hash: &str,
) -> Result<bool, ApiError> {
    let updated = sqlx::query(
        "UPDATE mcp_invocations SET execution_state = 'running', executed_at = now() \
         WHERE id = (              SELECT id FROM mcp_invocations              WHERE tenant_id = $1 AND actor_user_id = $2 AND server_id = $3 AND tool_name = $4 \
               AND approved_schema_sha256 = $5 AND jcs_args_hash = $6 \
               AND decision = 'approved' AND execution_state = 'ready' AND expires_at > now() \
             ORDER BY created_at DESC LIMIT 1 FOR UPDATE SKIP LOCKED)          RETURNING id",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(actor.as_uuid())
    .bind(server_id)
    .bind(tool_name)
    .bind(approved_schema_sha256)
    .bind(jcs_args_hash)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?
    .rows_affected();
    Ok(updated == 1)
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
        let data = rows.into_iter().map(invocation_dto).collect();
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
        tx.commit().await.map_err(|_| internal())?;
        let Some(row) = row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        Ok(Json(invocation_dto(row)).into_response())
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
        let mut tx = tenant_tx(&state, &principal).await?;
        #[derive(Debug, sqlx::FromRow)]
        struct DecisionRow {
            id: Uuid,
            server_id: Uuid,
            tool_name: String,
            security_revision: i64,
            decision: String,
            approved_schema_sha256: String,
            jcs_args_hash: String,
            expires_at: DateTime<Utc>,
        }
        let row: Option<DecisionRow> = sqlx::query_as(
            "SELECT id, server_id, tool_name, security_revision, decision, \
                    approved_schema_sha256, jcs_args_hash, expires_at \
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
        let DecisionRow {
            id: invocation_id,
            server_id,
            tool_name,
            security_revision,
            decision,
            approved_schema_sha256,
            jcs_args_hash,
            expires_at,
        } = row;

        if let Some(expected) = body.expected_revision
            && expected != security_revision
        {
            return Err(ApiError::new(ErrorCode::Conflict));
        }
        if decision != "pending" {
            if decision != body.decision {
                return Err(ApiError::new(ErrorCode::Conflict));
            }
            // Idempotent replay: return the current state rather than conflicting.
            let sql = format!("{INVOCATION_SELECT} WHERE i.id = $1");
            let current: InvocationRow = sqlx::query_as(&sql)
                .bind(invocation_id)
                .fetch_one(tx.conn())
                .await
                .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok(Json(invocation_dto(current)).into_response());
        }
        if expires_at <= Utc::now() {
            sqlx::query(
                "UPDATE mcp_invocations SET decision = 'expired', execution_state = 'denied', \
                     decided_at = now() WHERE id = $1 AND decision = 'pending'",
            )
            .bind(invocation_id)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            return Err(ApiError::new(ErrorCode::Conflict));
        }

        let (next_execution, action) = if body.decision == "approved" {
            ("ready", "mcp.invocation.approved")
        } else {
            ("denied", "mcp.invocation.denied")
        };
        sqlx::query(
            "UPDATE mcp_invocations SET decision = $2, execution_state = $3, decided_at = now() \
             WHERE id = $1 AND decision = 'pending'",
        )
        .bind(invocation_id)
        .bind(&body.decision)
        .bind(next_execution)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;

        if body.decision == "approved" {
            // Mint the legacy single-use approval so an in-flight chat retry can resume without
            // knowing about durable invocations at all.
            let approval_expiry = Utc::now() + TimeDelta::seconds(INVOCATION_TTL_SECONDS);
            let version = i32::try_from(security_revision).unwrap_or(1);
            sqlx::query(
                "INSERT INTO mcp_approvals \
                   (id, tenant_id, actor_user_id, server_id, tool_name, resource_version, \
                    tool_schema_sha256, jcs_args_hash, expires_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(server_id)
            .bind(&tool_name)
            .bind(version)
            .bind(&approved_schema_sha256)
            .bind(&jcs_args_hash)
            .bind(approval_expiry)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        }
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(principal.user_id),
                action: action.to_owned(),
                resource_kind: "mcp_server".to_owned(),
                resource_id: Some(server_id),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: request_id::current(),
                metadata: json!({
                    "invocationId": invocation_id,
                    "toolName": tool_name,
                    "decision": body.decision,
                    "securityRevision": security_revision,
                }),
            },
        )
        .await
        .map_err(|_| internal())?;

        let sql = format!("{INVOCATION_SELECT} WHERE i.id = $1");
        let updated: InvocationRow = sqlx::query_as(&sql)
            .bind(invocation_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(invocation_dto(updated)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/mcp/servers/{id}/tools/{tool_id}/preview", tag = "mcp",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("tool_id" = Uuid, Path)),
    request_body = McpPreviewRequest,
    responses((status = 200, body = McpPreviewResponse), (status = 400), (status = 401), (status = 404))
)]
async fn preview_tool(
    State(state): State<AppState>,
    Path((server_id, tool_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<McpPreviewRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        #[derive(Debug, sqlx::FromRow)]
        struct PreviewToolRow {
            tool_name: String,
            input_schema: Value,
            pinned_params: Value,
            approval_policy: String,
            approved_schema_sha256: String,
            observed_schema_sha256: String,
            catalog_state: String,
            is_delegated_enabled: bool,
            schema_sha256: String,
            server_name: String,
            id: Uuid,
            credential_mode: String,
        }
        let tool_row = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_mcp_access(&mut tx, principal.user_id, server_id, AccessLevel::View).await?;
            let row: Option<PreviewToolRow> = sqlx::query_as(
                "SELECT t.tool_name, t.input_schema, t.pinned_params, t.approval_policy, \
                        t.approved_schema_sha256, t.observed_schema_sha256, t.catalog_state, \
                        t.is_delegated_enabled, t.schema_sha256, s.name AS server_name, t.id, \
                        s.credential_mode \
                 FROM mcp_tools t \
                 JOIN mcp_servers s ON s.tenant_id = t.tenant_id AND s.id = t.server_id \
                 WHERE t.id = $1 AND s.id = $2",
            )
            .bind(tool_id)
            .bind(server_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            let Some(row) = row else {
                return Err(ApiError::new(ErrorCode::NotFound));
            };
            row
        };
        let PreviewToolRow {
            tool_name,
            input_schema,
            pinned_params,
            approval_policy,
            approved_schema_sha256,
            observed_schema_sha256,
            catalog_state,
            is_delegated_enabled: _is_delegated_enabled,
            schema_sha256,
            server_name,
            id: preview_tool_id,
            credential_mode,
        } = tool_row;
        let args = if body.args.is_null() {
            json!({})
        } else {
            body.args.clone()
        };
        let pin = agents_mcp::ToolSchemaPin {
            tool_name: tool_name.clone(),
            schema_sha256: approved_schema_sha256.clone(),
            additional_properties_forbidden: input_schema
                .get("additionalProperties")
                .and_then(Value::as_bool)
                == Some(false),
            pinned_params: pinned_params.as_object().cloned().unwrap_or_default(),
            is_delegated_enabled: true,
        };
        let allowed = input_schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|map| map.keys().map(String::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let active = catalog_state == "active" && approved_schema_sha256 == observed_schema_sha256;
        if !active {
            // A drifted tool is never previewed against the stale approved pin: fail closed with
            // the same reason dispatch will use, before any credential or network work happens.
            return Ok(Json(McpPreviewResponse {
                valid: false,
                prepared_args: json!({}),
                schema_hash: approved_schema_sha256,
                approval_required: true,
                effective_credential_mode: credential_mode,
                executed: false,
                output: None,
                error: Some(
                    "mcp_schema_drift_detected: the tool schema changed and needs re-approval"
                        .to_owned(),
                ),
            })
            .into_response());
        }
        let prepared = agents_mcp::prepare_tool_arguments(&pin, &input_schema, &args, &allowed);
        let prepared_args = match prepared {
            Ok(value) => value,
            Err(err) => {
                return Ok(Json(McpPreviewResponse {
                    valid: false,
                    prepared_args: json!({}),
                    schema_hash: approved_schema_sha256,
                    approval_required: approval_policy != "automatic",
                    effective_credential_mode: credential_mode,
                    executed: false,
                    output: None,
                    error: Some(err.to_string()),
                })
                .into_response());
            }
        };
        let approval_required = approval_policy != "automatic";
        if body.execute.unwrap_or(false) {
            let tool = AuthorizedMcpTool {
                tool_id: preview_tool_id,
                server_id,
                server_name,
                alias_name: tool_name.clone(),
                tool_name: tool_name.clone(),
                description: String::new(),
                input_schema: input_schema.clone(),
            };
            let origin = Uuid::now_v7().to_string();
            match dispatch_mcp_tool_for_origin(
                &state,
                &principal,
                &tool,
                &prepared_args,
                "playground",
                &origin,
                false,
            )
            .await
            {
                crate::routes_workspace::mcp_dispatch::McpDispatchOutcome::Executed {
                    ok,
                    summary,
                    payload,
                } => {
                    return Ok(Json(McpPreviewResponse {
                        valid: active,
                        prepared_args,
                        schema_hash: schema_sha256,
                        approval_required: false,
                        effective_credential_mode: credential_mode,
                        executed: true,
                        output: Some(if ok {
                            payload
                        } else {
                            json!({ "summary": summary, "detail": payload })
                        }),
                        error: None,
                    })
                    .into_response());
                }
                crate::routes_workspace::mcp_dispatch::McpDispatchOutcome::ApprovalRequired {
                    summary,
                    approval_request,
                    ..
                } => {
                    return Ok(Json(McpPreviewResponse {
                        valid: active,
                        prepared_args,
                        schema_hash: approved_schema_sha256,
                        approval_required: true,
                        effective_credential_mode: credential_mode,
                        executed: false,
                        output: Some(json!({
                            "summary": summary,
                            "approvalRequest": approval_request,
                        })),
                        error: None,
                    })
                    .into_response());
                }
            }
        }
        Ok(Json(McpPreviewResponse {
            valid: active,
            prepared_args,
            schema_hash: approved_schema_sha256,
            approval_required,
            effective_credential_mode: credential_mode,
            executed: false,
            output: None,
            error: if active {
                None
            } else {
                Some("catalog drift: the tool schema changed and needs re-approval".to_owned())
            },
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(list_requests))
        .routes(routes!(get_request))
        .routes(routes!(decide_request))
        .routes(routes!(preview_tool))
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
