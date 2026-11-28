//! Multi-bucket credit balances, idempotent IDR checkout, and signed Midtrans settlement.

use agents_billing::midtrans::{WebhookEventKey, verify_midtrans_signature};
use agents_billing::plans::{PlanTier, TOPUP_PRICE_PER_CREDIT_IDR};
use agents_kernel::{ApiError, ErrorCode, Money};
use agents_mcp::jcs::{canonical_json, sha256_hex};
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use chrono::{Duration, Utc};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::dto::{
    CheckoutKind, CheckoutRequest, CheckoutResponse, CreditsResponse, MidtransWebhookBody,
    WebhookResponse,
};
use super::shared::{authenticate, hex_to_bytes, tenant_tx};
use crate::AppState;
use crate::http::request_id;

/// Parses Midtrans `gross_amount` (whole IDR like `"150000"` or `"150000.00"`).
fn parse_gross_amount_idr(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if let Some((whole, frac)) = trimmed.split_once('.') {
        if !frac.bytes().all(|b| b == b'0') {
            return None;
        }
        whole.parse::<i64>().ok().filter(|&v| v > 0)
    } else {
        trimmed.parse::<i64>().ok().filter(|&v| v > 0)
    }
}

#[utoipa::path(
    get,
    path = "/v1/billing/credits",
    tag = "billing",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Active remaining credits by bucket", body = CreditsResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_credits(
    State(state): State<AppState>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let rows: Vec<(String, i64)> = match sqlx::query_as(
        "SELECT bucket_kind, COALESCE(SUM(remaining_credits), 0)::bigint \
         FROM credit_grants \
         WHERE tenant_id = $1 AND remaining_credits > 0 \
           AND (expires_at IS NULL OR expires_at > now()) \
         GROUP BY bucket_kind",
    )
    .bind(principal.tenant_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let mut response = CreditsResponse {
        included_remaining: 0,
        pooled_remaining: 0,
        topup_remaining: 0,
        total_remaining: 0,
    };
    for (bucket, remaining) in rows {
        match bucket.as_str() {
            "included" => response.included_remaining = remaining,
            "pooled" => response.pooled_remaining = remaining,
            "topup" => response.topup_remaining = remaining,
            _ => {}
        }
        response.total_remaining = response.total_remaining.saturating_add(remaining);
    }
    match tx.commit().await {
        Ok(()) => Json(response).into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

/// Computes the locked whole-IDR amount and credits for a checkout without any I/O.
fn price_checkout(body: &CheckoutRequest) -> Result<(Money, i64), ApiError> {
    match body.kind {
        CheckoutKind::Plan => {
            let Some(tier) = body.tier else {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            };
            if tier == PlanTier::Free {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
            let config = tier.config();
            let credits = i64::try_from(config.frontier_credits)
                .map_err(|_| ApiError::new(ErrorCode::InvalidRequest))?;
            Ok((config.price, credits))
        }
        CheckoutKind::Topup => {
            let credits = body
                .credits
                .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
            if !(1..=100_000).contains(&credits) {
                return Err(ApiError::new(ErrorCode::InvalidRequest));
            }
            let amount = credits
                .checked_mul(TOPUP_PRICE_PER_CREDIT_IDR)
                .ok_or_else(|| ApiError::new(ErrorCode::InvalidRequest))?;
            Ok((Money::idr(amount), credits))
        }
    }
}

#[utoipa::path(
    post,
    path = "/v1/billing/checkout",
    tag = "billing",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = CheckoutRequest,
    responses(
        (status = 200, description = "Payment order; replaying the key returns the same order", body = CheckoutResponse),
        (status = 400, description = "Missing Idempotency-Key or invalid plan/top-up"),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_checkout(
    State(state): State<AppState>,
    method: axum::http::Method,
    uri: axum::http::Uri,
    headers: HeaderMap,
    Json(body): Json<CheckoutRequest>,
) -> Response {
    let req_id = request_id::current();
    let principal = match authenticate(&state, &method, &uri, &headers).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let Some(idem_key) = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty() && value.len() <= 128)
    else {
        return ApiError::new(ErrorCode::InvalidRequest)
            .message("Idempotency-Key header is required")
            .into_response(&req_id);
    };
    let (amount, credits) = match price_checkout(&body) {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let request_sha = hex_to_bytes(&sha256_hex(&canonical_json(
        &serde_json::to_value(&body).unwrap_or_default(),
    )));
    let external_order_id = format!("{}-{}", principal.tenant_id, idem_key);

    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    type ReplayRow = (Vec<u8>, serde_json::Value);
    let replay: Option<ReplayRow> = match sqlx::query_as(
        "SELECT request_sha256, response_body FROM idempotency_keys \
         WHERE tenant_id = $1 AND idempotency_key = $2 AND expires_at > now()",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(idem_key)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    if let Some((stored_sha, value)) = replay {
        let _ = tx.rollback().await;
        if stored_sha != request_sha {
            return ApiError::new(ErrorCode::InvalidRequest)
                .message("Idempotency-Key already used with a different request payload")
                .into_response(&req_id);
        }
        return match serde_json::from_value::<CheckoutResponse>(value) {
            Ok(response) => Json(response).into_response(),
            Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
    }

    type OrderRow = (Uuid, String, i64, i64, String);
    let stored_order: Option<OrderRow> = match sqlx::query_as(
        "SELECT r_order_id, r_external_order_id, r_amount_idr, r_credits_granted, r_status \
         FROM create_payment_order_for_app($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(&external_order_id)
    .bind(amount.amount)
    .bind(credits)
    .fetch_optional(tx.conn())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((order_id, stored_ext_id, stored_amount, stored_credits, stored_status)) =
        stored_order
    else {
        return ApiError::new(ErrorCode::Internal).into_response(&req_id);
    };
    if stored_amount != amount.amount || stored_credits != credits {
        let _ = tx.rollback().await;
        return ApiError::new(ErrorCode::InvalidRequest)
            .message("Idempotency-Key already bound to an order with different pricing")
            .into_response(&req_id);
    }
    let response = CheckoutResponse {
        order_id,
        external_order_id: stored_ext_id,
        amount: Money::idr(stored_amount),
        credits_granted: stored_credits,
        status: stored_status,
    };

    let expires_at = Utc::now().checked_add_signed(Duration::hours(24));
    let recorded = sqlx::query(
        "INSERT INTO idempotency_keys \
           (tenant_id, idempotency_key, request_sha256, response_status, response_body, expires_at) \
         VALUES ($1, $2, $3, 200, $4, $5) \
         ON CONFLICT (tenant_id, idempotency_key) DO NOTHING",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(idem_key)
    .bind(&request_sha)
    .bind(sqlx::types::Json(&response))
    .bind(expires_at)
    .execute(tx.conn())
    .await;
    match recorded {
        Ok(_) => match tx.commit().await {
            Ok(()) => Json(response).into_response(),
            Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
        },
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

#[utoipa::path(
    post,
    path = "/v1/webhooks/midtrans",
    tag = "billing",
    request_body = MidtransWebhookBody,
    responses(
        (status = 200, description = "Notification accepted; first settled event credits the order once", body = WebhookResponse),
        (status = 400, description = "Invalid gross amount or mismatched signed status code"),
        (status = 401, description = "Invalid provider signature"),
        (status = 404, description = "Unknown payment order"),
        (status = 503, description = "Webhook signing key is not configured")
    )
)]
async fn midtrans_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<MidtransWebhookBody>,
) -> Response {
    let req_id = request_id::current();
    let Some(server_key) = state.midtrans_server_key.as_ref() else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let Some(app_pool) = &state.db else {
        return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
    };
    let signature = body.signature_key.as_deref().or_else(|| {
        headers
            .get("x-midtrans-signature")
            .and_then(|value| value.to_str().ok())
    });
    let Some(signature) = signature else {
        return ApiError::new(ErrorCode::Unauthenticated).into_response(&req_id);
    };
    if !verify_midtrans_signature(
        &body.order_id,
        &body.status_code,
        &body.gross_amount,
        server_key,
        signature,
    ) {
        return ApiError::new(ErrorCode::Unauthenticated).into_response(&req_id);
    }
    let Some(gross_amount_idr) = parse_gross_amount_idr(&body.gross_amount) else {
        return ApiError::new(ErrorCode::InvalidRequest)
            .message("grossAmount must be a positive whole IDR amount")
            .into_response(&req_id);
    };
    let event_key = WebhookEventKey::with_fraud_status(
        &body.order_id,
        &body.transaction_status,
        body.fraud_status.as_deref(),
    );
    // M1: Midtrans signature covers status_code; never credit unless signed status_code == "200".
    if event_key.transaction_status == "settled" && body.status_code.trim() != "200" {
        return ApiError::new(ErrorCode::InvalidRequest)
            .message("Settled notification requires signed status_code 200")
            .into_response(&req_id);
    }
    let payload_sha = hex_to_bytes(&sha256_hex(&canonical_json(
        &serde_json::to_value(&body).unwrap_or_default(),
    )));
    // H2 + M1 + M8: Lock order, check amount, dedup payment_events, transition status, and
    // insert credit_grants atomically inside ONE single transaction via SECURITY DEFINER.
    let result: Option<(String, bool)> = match sqlx::query_as(
        "SELECT outcome, credited FROM settle_midtrans_order($1, $2, $3, $4, $5, $6)",
    )
    .bind(&body.order_id)
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(&event_key.transaction_status)
    .bind(&payload_sha)
    .bind(gross_amount_idr)
    .fetch_optional(app_pool.raw_pool())
    .await
    {
        Ok(row) => row,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    match result.as_ref().map(|(o, c)| (o.as_str(), *c)) {
        Some(("not_found", _)) | None => ApiError::new(ErrorCode::NotFound).into_response(&req_id),
        Some(("amount_mismatch", _)) => ApiError::new(ErrorCode::InvalidRequest)
            .message("Notification grossAmount does not match order amount")
            .into_response(&req_id),
        Some((_outcome, credited)) => Json(WebhookResponse {
            received: true,
            status: event_key.transaction_status,
            credited,
        })
        .into_response(),
    }
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_credits))
        .routes(routes!(create_checkout))
        .routes(routes!(midtrans_webhook))
}
