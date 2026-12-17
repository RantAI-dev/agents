//! `GET /v1/admin/motion/scorecard`: staff/admin percentile read over pilot histograms.

use std::collections::BTreeMap;

use agents_kernel::{ApiError, ErrorCode};
use agents_worker::motion::{PilotDimension, PilotMetric, PilotScorecardRow};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::mcp_policy::is_tenant_admin;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionScorecardQuery {
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionScorecardRowDto {
    pub metric: String,
    /// `desktop`/`phone` for client metrics, or `proof720`/`delivery1080` for export metrics.
    pub device: String,
    pub unit: String,
    pub count: i64,
    pub errors: i64,
    pub p50: Option<u64>,
    pub p95: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionScorecardDto {
    pub from: String,
    pub to: String,
    pub data: Vec<MotionScorecardRowDto>,
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn parse_date(raw: Option<&str>, field: &str) -> Result<NaiveDate, ApiError> {
    let value = raw
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(invalid)?;
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| {
        ApiError::new(ErrorCode::InvalidRequest)
            .message(format!("{field} must be a YYYY-MM-DD date."))
    })
}

#[utoipa::path(
    get, path = "/v1/admin/motion/scorecard", tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("from" = String, Query, description = "Inclusive UTC start date (YYYY-MM-DD)"),
        ("to" = String, Query, description = "Inclusive UTC end date (YYYY-MM-DD)")
    ),
    responses(
        (status = 200, body = MotionScorecardDto),
        (status = 400, description = "Invalid date range"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Tenant admin required")
    )
)]
async fn motion_scorecard(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    query: Result<Query<MotionScorecardQuery>, QueryRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let Ok(Query(query)) = query else {
            return Err(invalid());
        };
        let from = parse_date(query.from.as_deref(), "from")?;
        let to = parse_date(query.to.as_deref(), "to")?;
        if from > to {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        if !is_tenant_admin(&mut tx, principal.user_id).await? {
            tx.rollback().await.map_err(|_| internal())?;
            return Err(ApiError::new(ErrorCode::PermissionDenied));
        }
        let rows: Vec<(NaiveDate, String, String, Vec<i64>, i64)> = sqlx::query_as(
            "SELECT day, metric, dimension, bucket_counts, error_count \
             FROM read_motion_pilot_histograms($1, $2)",
        )
        .bind(from)
        .bind(to)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        let mut grouped: BTreeMap<(PilotMetric, PilotDimension), (Vec<i64>, i64)> = BTreeMap::new();
        for (_, metric, dimension, bucket_counts, error_count) in rows {
            let (Some(metric), Some(dimension)) = (
                PilotMetric::parse(&metric),
                PilotDimension::parse(&dimension),
            ) else {
                continue;
            };
            let entry = grouped
                .entry((metric, dimension))
                .or_insert_with(|| (vec![0; bucket_counts.len()], 0));
            if entry.0.len() < bucket_counts.len() {
                entry.0.resize(bucket_counts.len(), 0);
            }
            for (index, count) in bucket_counts.into_iter().enumerate() {
                if let Some(slot) = entry.0.get_mut(index) {
                    *slot = slot.saturating_add(count);
                }
            }
            entry.1 = entry.1.saturating_add(error_count);
        }
        let data = grouped
            .into_iter()
            .map(|((metric, dimension), (bucket_counts, errors))| {
                let row =
                    PilotScorecardRow::from_aggregate(metric, dimension, &bucket_counts, errors);
                MotionScorecardRowDto {
                    metric: metric.as_str().to_owned(),
                    device: dimension.as_str().to_owned(),
                    unit: metric.unit().to_owned(),
                    count: row.count,
                    errors: row.errors,
                    p50: row.p50,
                    p95: row.p95,
                }
            })
            .collect();
        Ok(Json(MotionScorecardDto {
            from: from.format("%Y-%m-%d").to_string(),
            to: to.format("%Y-%m-%d").to_string(),
            data,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(motion_scorecard))
}
