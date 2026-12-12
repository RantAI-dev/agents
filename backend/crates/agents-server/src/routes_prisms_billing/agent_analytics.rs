//! Privacy-preserving per-agent/per-version analytics (zero prompt or response content),
//! split out of `agent_evals.rs` so each file stays focused.

use std::collections::BTreeMap;

use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, UserId};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::agent_evals_dto::{AgentAnalyticsDto, AgentAnalyticsToolDto, AgentAnalyticsVersionDto};
use super::shared::{authenticate, authorize, resource_request, tenant_tx};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::mcp_grants::visible_among;

/// The MCP tool names in this agent's events that the viewer may read. An allowlist, so a name first
/// used after this query stays hidden.
///
/// An event stores the tool's name without its server, so the name decides. It is shown only when a
/// server the viewer can see offers such a tool. When the agent uses that name on a server they
/// cannot see, one of the agent's own visible servers has to offer it; otherwise an unrelated server
/// of the viewer would confirm what the hidden one does. A name no server offers any more is hidden.
///
/// Limit: two servers of this agent offering the same name share one row, so a viewer who sees only
/// one of them reads the calls of both under a name they already know.
async fn shown_tool_names(
    tx: &mut TenantTx<'_>,
    viewer: UserId,
    agent_id: Uuid,
) -> Result<Vec<String>, ApiError> {
    let used: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT tool_name FROM agent_tool_events \
         WHERE agent_id = $1 AND tool_kind = 'mcp'",
    )
    .bind(agent_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    if used.is_empty() {
        return Ok(Vec::new());
    }
    let offers: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT t.server_id, t.tool_name, \
                EXISTS (SELECT 1 FROM agent_mcp_profiles p \
                        WHERE p.agent_id = $2 AND p.server_id = t.server_id) \
                OR EXISTS (SELECT 1 FROM agents a \
                           WHERE a.id = $2 AND t.id = ANY(a.tool_ids)) \
                OR EXISTS (SELECT 1 FROM agent_versions v \
                           WHERE v.agent_id = $2 AND t.id = ANY(v.tool_ids)) \
         FROM mcp_tools t WHERE t.tool_name = ANY($1)",
    )
    .bind(&used)
    .bind(agent_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let servers: Vec<Uuid> = offers.iter().map(|(server, ..)| *server).collect();
    let visible = visible_among(tx, viewer, &servers).await?;
    Ok(used
        .into_iter()
        .filter(|name| {
            let offered = |seen: bool, by_agent: bool| {
                offers.iter().any(|(server, tool, bound)| {
                    tool == name && visible.contains(server) == seen && (*bound || !by_agent)
                })
            };
            offered(true, false) && (!offered(false, true) || offered(true, true))
        })
        .collect())
}

#[utoipa::path(
    get,
    path = "/v1/agents/{id}/analytics",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    responses(
        (status = 200, description = "Privacy-preserving per-agent/per-version analytics (zero prompt text)", body = AgentAnalyticsDto),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Agent not found or not granted")
    )
)]
async fn get_agent_analytics(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: Result<Response, ApiError> = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let req = resource_request(
            principal.user_id,
            "agents",
            "agent",
            id,
            "view",
            AccessLevel::View,
        );
        authorize(&mut tx, &req, ErrorCode::NotFound).await?;

        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agents WHERE id = $1 AND deleted_at IS NULL)",
        )
        .bind(id)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        if !exists {
            return Err(ApiError::new(ErrorCode::NotFound));
        }

        // Map version UUID -> integer version number for clean reporting.
        let version_rows: Vec<(Uuid, i32)> =
            sqlx::query_as("SELECT id, version FROM agent_versions WHERE agent_id = $1")
                .bind(id)
                .fetch_all(tx.conn())
                .await
                .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        let version_numbers: BTreeMap<Uuid, i32> = version_rows.into_iter().collect();

        let run_aggs: Vec<(Option<Uuid>, i64, i64)> = sqlx::query_as(
            "SELECT agent_version_id, count(*)::bigint, \
                    count(*) FILTER (WHERE status = 'failed')::bigint \
             FROM chat_runs WHERE agent_id = $1 \
             GROUP BY agent_version_id",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let usage_aggs: Vec<(Option<Uuid>, i64, i64)> = sqlx::query_as(
            "SELECT agent_version_id, \
                    COALESCE(SUM(input_tokens), 0)::bigint, \
                    COALESCE(SUM(output_tokens), 0)::bigint \
             FROM usage_events WHERE agent_id = $1 \
             GROUP BY agent_version_id",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let tool_ver_aggs: Vec<(Option<Uuid>, i64)> = sqlx::query_as(
            "SELECT agent_version_id, count(*)::bigint \
             FROM agent_tool_events WHERE agent_id = $1 \
             GROUP BY agent_version_id",
        )
        .bind(id)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let shown_tools = shown_tool_names(&mut tx, principal.user_id, id).await?;
        let tool_rows: Vec<(String, Option<String>, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT tool_kind, \
                    CASE WHEN tool_kind = 'mcp' AND NOT (tool_name = ANY($2)) THEN NULL \
                         ELSE tool_name END AS shown_name, \
                    count(*)::bigint, \
                    count(*) FILTER (WHERE NOT ok)::bigint, \
                    count(*) FILTER (WHERE approval_required)::bigint, \
                    COALESCE(AVG(elapsed_ms), 0)::bigint \
             FROM agent_tool_events WHERE agent_id = $1 \
             GROUP BY tool_kind, shown_name \
             ORDER BY count(*) DESC LIMIT 30",
        )
        .bind(id)
        .bind(&shown_tools)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let (total_tool_calls, failed_tool_calls, avg_tool_latency_ms): (i64, i64, i64) =
            sqlx::query_as(
                "SELECT count(*)::bigint, \
                        count(*) FILTER (WHERE NOT ok)::bigint, \
                        COALESCE(AVG(elapsed_ms), 0)::bigint \
                 FROM agent_tool_events WHERE agent_id = $1",
            )
            .bind(id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;

        let mut by_ver_map: BTreeMap<Option<Uuid>, AgentAnalyticsVersionDto> = BTreeMap::new();
        for (ver_id, runs, failed_runs) in run_aggs {
            let entry = by_ver_map
                .entry(ver_id)
                .or_insert_with(|| AgentAnalyticsVersionDto {
                    agent_version_id: ver_id,
                    version: ver_id.and_then(|vid| version_numbers.get(&vid).copied()),
                    runs: 0,
                    failed_runs: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    tool_calls: 0,
                });
            entry.runs = runs;
            entry.failed_runs = failed_runs;
        }
        for (ver_id, in_tok, out_tok) in usage_aggs {
            let entry = by_ver_map
                .entry(ver_id)
                .or_insert_with(|| AgentAnalyticsVersionDto {
                    agent_version_id: ver_id,
                    version: ver_id.and_then(|vid| version_numbers.get(&vid).copied()),
                    runs: 0,
                    failed_runs: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    tool_calls: 0,
                });
            entry.input_tokens = in_tok;
            entry.output_tokens = out_tok;
        }
        for (ver_id, calls) in tool_ver_aggs {
            let entry = by_ver_map
                .entry(ver_id)
                .or_insert_with(|| AgentAnalyticsVersionDto {
                    agent_version_id: ver_id,
                    version: ver_id.and_then(|vid| version_numbers.get(&vid).copied()),
                    runs: 0,
                    failed_runs: 0,
                    input_tokens: 0,
                    output_tokens: 0,
                    tool_calls: 0,
                });
            entry.tool_calls = calls;
        }

        let mut by_version: Vec<AgentAnalyticsVersionDto> = by_ver_map.into_values().collect();
        by_version.sort_by_key(|a| std::cmp::Reverse(a.version));

        let total_runs: i64 = by_version.iter().map(|v| v.runs).sum();
        let failed_runs: i64 = by_version.iter().map(|v| v.failed_runs).sum();
        let input_tokens: i64 = by_version.iter().map(|v| v.input_tokens).sum();
        let output_tokens: i64 = by_version.iter().map(|v| v.output_tokens).sum();
        let failure_rate = if total_runs > 0 {
            (failed_runs as f64) / (total_runs as f64)
        } else {
            0.0
        };

        let by_tool = tool_rows
            .into_iter()
            .map(
                |(tool_kind, tool_name, calls, failed_calls, approval_requests, avg_latency_ms)| {
                    AgentAnalyticsToolDto {
                        tool_kind,
                        name_hidden: tool_name.is_none(),
                        tool_name: tool_name.unwrap_or_default(),
                        calls,
                        failed_calls,
                        approval_requests,
                        avg_latency_ms,
                    }
                },
            )
            .collect();

        Ok(Json(AgentAnalyticsDto {
            total_runs,
            failed_runs,
            failure_rate,
            input_tokens,
            output_tokens,
            total_tool_calls,
            failed_tool_calls,
            avg_tool_latency_ms,
            by_version,
            by_tool,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(get_agent_analytics))
}
