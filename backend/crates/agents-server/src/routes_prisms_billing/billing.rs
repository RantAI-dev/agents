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
use super::shared::{authenticate, hex_to_bytes, maintenance_pool, tenant_tx, tenant_tx_for};
use crate::AppState;
use crate::http::request_id;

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
    let request_sha = sha256_hex(&canonical_json(
        &serde_json::to_value(&body).unwrap_or_default(),
    ));
    let external_order_id = format!("{}-{}", principal.tenant_id, idem_key);

    let mut tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let replay: Option<serde_json::Value> = match sqlx::query_scalar(
        "SELECT response_body FROM idempotency_keys \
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
    if let Some(value) = replay {
        let _ = tx.rollback().await;
        return match serde_json::from_value::<CheckoutResponse>(value) {
            Ok(response) => Json(response).into_response(),
            Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
        };
    }
    let _ = tx.rollback().await;

    let pool = match maintenance_pool().await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let order_id = Uuid::now_v7();
    let inserted: Option<Uuid> = match sqlx::query_scalar(
        "INSERT INTO payment_orders \
           (id, tenant_id, external_order_id, amount_idr, credits_granted, status) \
         VALUES ($1, $2, $3, $4, $5, 'pending') \
         ON CONFLICT (external_order_id) DO NOTHING RETURNING id",
    )
    .bind(order_id)
    .bind(principal.tenant_id.as_uuid())
    .bind(&external_order_id)
    .bind(amount.amount)
    .bind(credits)
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let order_id = if let Some(id) = inserted {
        id
    } else {
        match sqlx::query_scalar(
            "SELECT id FROM payment_orders WHERE external_order_id = $1 AND tenant_id = $2",
        )
        .bind(&external_order_id)
        .bind(principal.tenant_id.as_uuid())
        .fetch_optional(pool.raw_pool())
        .await
        {
            Ok(Some(id)) => id,
            Ok(None) | Err(_) => {
                return ApiError::new(ErrorCode::Internal).into_response(&req_id);
            }
        }
    };
    let response = CheckoutResponse {
        order_id,
        external_order_id: external_order_id.clone(),
        amount,
        credits_granted: credits,
        status: "pending".to_owned(),
    };

    let mut idem_tx = match tenant_tx(&state, &principal).await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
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
    .bind(hex_to_bytes(&request_sha))
    .bind(sqlx::types::Json(&response))
    .bind(expires_at)
    .execute(idem_tx.conn())
    .await;
    match recorded {
        Ok(_) => match idem_tx.commit().await {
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
    let pool = match maintenance_pool().await {
        Ok(value) => value,
        Err(err) => return err.into_response(&req_id),
    };
    let order: Option<(Uuid, uuid::Uuid, i64)> = match sqlx::query_as(
        "SELECT id, tenant_id, credits_granted FROM payment_orders WHERE external_order_id = $1",
    )
    .bind(&body.order_id)
    .fetch_optional(pool.raw_pool())
    .await
    {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let Some((order_id, tenant_id, credits_granted)) = order else {
        return ApiError::new(ErrorCode::NotFound).into_response(&req_id);
    };
    let event_key = WebhookEventKey::with_fraud_status(
        &body.order_id,
        &body.transaction_status,
        body.fraud_status.as_deref(),
    );
    let payload_sha = sha256_hex(&canonical_json(
        &serde_json::to_value(&body).unwrap_or_default(),
    ));
    let mut mtx = match pool.raw_pool().begin().await {
        Ok(value) => value,
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let inserted = match sqlx::query(
        "INSERT INTO payment_events (id, order_id, status, payload_sha256) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (order_id, status) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(order_id)
    .bind(&event_key.transaction_status)
    .bind(hex_to_bytes(&payload_sha))
    .execute(&mut *mtx)
    .await
    {
        Ok(result) => result.rows_affected(),
        Err(_) => return ApiError::new(ErrorCode::Internal).into_response(&req_id),
    };
    let first_settlement = inserted > 0 && event_key.transaction_status == "settled";
    if first_settlement {
        let Some(app_pool) = &state.db else {
            let _ = mtx.rollback().await;
            return ApiError::new(ErrorCode::Unavailable).into_response(&req_id);
        };
        let mut grant_tx = match tenant_tx_for(
            app_pool,
            agents_kernel::TenantId::from_uuid(tenant_id),
            None,
        )
        .await
        {
            Ok(value) => value,
            Err(_) => {
                let _ = mtx.rollback().await;
                return ApiError::new(ErrorCode::Internal).into_response(&req_id);
            }
        };
        let granted = sqlx::query(
            "INSERT INTO credit_grants \
               (id, tenant_id, bucket_kind, initial_credits, remaining_credits, created_at) \
             VALUES ($1, $2, 'topup', $3, $3, now())",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_id)
        .bind(credits_granted)
        .execute(grant_tx.conn())
        .await
        .is_ok();
        if !granted || grant_tx.commit().await.is_err() {
            let _ = mtx.rollback().await;
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
        if sqlx::query(
            "UPDATE payment_orders SET status = 'settled', updated_at = now() WHERE id = $1",
        )
        .bind(order_id)
        .execute(&mut *mtx)
        .await
        .is_err()
        {
            let _ = mtx.rollback().await;
            return ApiError::new(ErrorCode::Internal).into_response(&req_id);
        }
    }
    match mtx.commit().await {
        Ok(()) => Json(WebhookResponse {
            received: true,
            status: event_key.transaction_status,
            credited: first_settlement,
        })
        .into_response(),
        Err(_) => ApiError::new(ErrorCode::Internal).into_response(&req_id),
    }
}

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_credits))
        .routes(routes!(create_checkout))
        .routes(routes!(midtrans_webhook))
}
