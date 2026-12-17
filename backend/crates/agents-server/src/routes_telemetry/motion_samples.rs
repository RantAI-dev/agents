//! `POST /v1/telemetry/motion`: authenticated, CSRF-protected, content-free client samples.

use std::collections::BTreeMap;

use agents_kernel::{ApiError, ErrorCode};
use agents_worker::motion::{PilotDimension, PilotMetric, bucket_index};
use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::motion_rate_limit;
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::authenticate;
use crate::routes_workspace::common::{ApiResult, internal};

const MAX_SAMPLES: usize = 50;
const MAX_VALUE_MS: f64 = 600_000.0;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MotionSampleMetric {
    FirstPreview,
    WarmSeek,
    LiveFrame,
    PinVisible,
    CommentAck,
    CompareToggle,
}

impl MotionSampleMetric {
    const fn pilot(self) -> PilotMetric {
        match self {
            Self::FirstPreview => PilotMetric::FirstPreview,
            Self::WarmSeek => PilotMetric::WarmSeek,
            Self::LiveFrame => PilotMetric::LiveFrame,
            Self::PinVisible => PilotMetric::PinVisible,
            Self::CommentAck => PilotMetric::CommentAck,
            Self::CompareToggle => PilotMetric::CompareToggle,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MotionSampleDevice {
    Desktop,
    Phone,
}

impl MotionSampleDevice {
    const fn pilot(self) -> PilotDimension {
        match self {
            Self::Desktop => PilotDimension::Desktop,
            Self::Phone => PilotDimension::Phone,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionSampleDto {
    pub metric: MotionSampleMetric,
    pub value_ms: f64,
    pub device: MotionSampleDevice,
}

#[derive(Debug, Clone, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MotionSamplesRequest {
    pub samples: Vec<MotionSampleDto>,
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn validate(samples: &[MotionSampleDto]) -> Result<(), ApiError> {
    if samples.len() > MAX_SAMPLES {
        return Err(invalid());
    }
    for sample in samples {
        if !sample.value_ms.is_finite() || sample.value_ms < 0.0 || sample.value_ms > MAX_VALUE_MS {
            return Err(invalid());
        }
    }
    Ok(())
}

#[utoipa::path(
    post, path = "/v1/telemetry/motion", tag = "telemetry",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = MotionSamplesRequest,
    responses(
        (status = 204, description = "Samples recorded in fixed histogram buckets"),
        (status = 400, description = "Invalid sample shape, metric, device, count or value"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "CSRF origin rejected"),
        (status = 429, description = "Per-user sample request limit exceeded")
    )
)]
async fn record_motion_samples(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    payload: Result<Json<MotionSamplesRequest>, JsonRejection>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let body = match payload {
            Ok(Json(body)) => body,
            Err(err) if err.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                return Err(ApiError::new(ErrorCode::PayloadTooLarge));
            }
            Err(_) => return Err(invalid()),
        };
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if let Err(retry_after) = motion_rate_limit::check(principal.user_id.as_uuid()) {
            return Err(ApiError::new(ErrorCode::RateLimited).retry_after(retry_after));
        }
        validate(&body.samples)?;
        if body.samples.is_empty() {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        type Aggregate = (i64, i64, i64);
        let mut aggregates: BTreeMap<(PilotMetric, PilotDimension, usize), Aggregate> =
            BTreeMap::new();
        for sample in &body.samples {
            let metric = sample.metric.pilot();
            let dimension = sample.device.pilot();
            let Some(bucket) = bucket_index(metric, sample.value_ms) else {
                return Err(invalid());
            };
            let entry = aggregates
                .entry((metric, dimension, bucket))
                .or_insert((0, 0, 0));
            entry.0 += 1;
            entry.1 += i64::from(metric.over_budget(dimension, sample.value_ms));
            entry.2 += i64::from(metric.is_slow_frame(sample.value_ms));
        }
        let mut metrics = Vec::with_capacity(aggregates.len());
        let mut dimensions = Vec::with_capacity(aggregates.len());
        let mut buckets = Vec::with_capacity(aggregates.len());
        let mut deltas = Vec::with_capacity(aggregates.len());
        let mut over_budget = Vec::with_capacity(aggregates.len());
        let mut slow_frames = Vec::with_capacity(aggregates.len());
        for ((metric, dimension, bucket), (count, over, slow)) in aggregates {
            metrics.push(metric.as_str().to_owned());
            dimensions.push(dimension.as_str().to_owned());
            buckets.push(i32::try_from(bucket).map_err(|_| internal())?);
            deltas.push(count);
            over_budget.push(over);
            slow_frames.push(slow);
        }
        let Some(pool) = &state.db else {
            return Err(ApiError::new(ErrorCode::Unavailable));
        };
        sqlx::query("SELECT record_motion_pilot_client_samples($1, $2, $3, $4, $5, $6, $7)")
            .bind(Utc::now().date_naive())
            .bind(&metrics)
            .bind(&dimensions)
            .bind(&buckets)
            .bind(&deltas)
            .bind(&over_budget)
            .bind(&slow_frames)
            .execute(pool.raw_pool())
            .await
            .map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(record_motion_samples))
        .layer(axum::extract::DefaultBodyLimit::max(
            crate::routes_prisms_billing::motion_body::MOTION_JSON_BODY_LIMIT,
        ))
}
