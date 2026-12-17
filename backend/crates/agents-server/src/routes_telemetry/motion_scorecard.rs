//! `GET /v1/admin/motion/scorecard`: staff-only percentile read over pilot histograms.

use std::collections::BTreeMap;

use agents_kernel::{ApiError, ErrorCode};
use agents_worker::motion::{PilotDimension, PilotMetric, PilotScorecardRow, scorecard_staff};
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
    pub over_budget_count: i64,
    pub slow_frame_count: i64,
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
        (status = 404, description = "Scorecard is not enabled for this caller")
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
        if !scorecard_staff(principal.user_id.as_uuid()) {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let Ok(Query(query)) = query else {
            return Err(invalid());
        };
        let from = parse_date(query.from.as_deref(), "from")?;
        let to = parse_date(query.to.as_deref(), "to")?;
        if from > to {
            return Err(invalid());
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        #[derive(sqlx::FromRow)]
        struct HistogramRow {
            day: NaiveDate,
            metric: String,
            dimension: String,
            bucket_counts: Vec<i64>,
            error_count: i64,
            over_budget_count: i64,
            slow_frame_count: i64,
        }
        let rows: Vec<HistogramRow> = sqlx::query_as(
            "SELECT day, metric, dimension, bucket_counts, error_count, \
                    over_budget_count, slow_frame_count \
             FROM read_motion_pilot_histograms($1, $2)",
        )
        .bind(from)
        .bind(to)
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        type Grouped = (Vec<i64>, i64, i64, i64);
        let mut grouped: BTreeMap<(PilotMetric, PilotDimension), Grouped> = BTreeMap::new();
        for row in rows {
            let _ = row.day;
            let (Some(metric), Some(dimension)) = (
                PilotMetric::parse(&row.metric),
                PilotDimension::parse(&row.dimension),
            ) else {
                continue;
            };
            let entry = grouped
                .entry((metric, dimension))
                .or_insert_with(|| (vec![0; row.bucket_counts.len()], 0, 0, 0));
            if entry.0.len() < row.bucket_counts.len() {
                entry.0.resize(row.bucket_counts.len(), 0);
            }
            for (index, count) in row.bucket_counts.into_iter().enumerate() {
                if let Some(slot) = entry.0.get_mut(index) {
                    *slot = slot.saturating_add(count);
                }
            }
            entry.1 = entry.1.saturating_add(row.error_count);
            entry.2 = entry.2.saturating_add(row.over_budget_count);
            entry.3 = entry.3.saturating_add(row.slow_frame_count);
        }
        let data = grouped
            .into_iter()
            .map(
                |((metric, dimension), (bucket_counts, errors, over_budget, slow_frames))| {
                    let row = PilotScorecardRow::from_aggregate_with_counts(
                        metric,
                        dimension,
                        &bucket_counts,
                        errors,
                        over_budget,
                        slow_frames,
                    );
                    MotionScorecardRowDto {
                        metric: metric.as_str().to_owned(),
                        device: dimension.as_str().to_owned(),
                        unit: metric.unit().to_owned(),
                        count: row.count,
                        errors: row.errors,
                        over_budget_count: row.over_budget_count,
                        slow_frame_count: row.slow_frame_count,
                        p50: row.p50,
                        p95: row.p95,
                    }
                },
            )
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
