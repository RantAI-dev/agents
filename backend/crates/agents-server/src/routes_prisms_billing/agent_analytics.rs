//! Privacy-preserving per-agent/per-version analytics (zero prompt or response content),
//! split out of `agent_evals.rs` so each file stays focused.

use std::collections::BTreeMap;

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode};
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

        let tool_rows: Vec<(String, String, i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT tool_kind, tool_name, count(*)::bigint, \
                    count(*) FILTER (WHERE NOT ok)::bigint, \
                    count(*) FILTER (WHERE approval_required)::bigint, \
                    COALESCE(AVG(elapsed_ms), 0)::bigint \
             FROM agent_tool_events WHERE agent_id = $1 \
             GROUP BY tool_kind, tool_name \
             ORDER BY count(*) DESC LIMIT 30",
        )
        .bind(id)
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
                        tool_name,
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
