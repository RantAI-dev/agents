//! TOTP second-factor enrollment, verification and removal.
//!
//! The seed is sealed with AES-256-GCM bound to `(tenant, user_mfa_factors, id, secret_envelope)`,
//! recovery codes are stored as SHA-256 hashes and consumed on first use, and a factor only
//! reports `enabled: true` once a real code has been verified.

use agents_auth::password::verify_password;
use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, format_iso_utc};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json as Jsonb;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::totp;
use super::{
    RECOVERY_CODE_COUNT, audit, field_error, internal, random_bytes, sha256, stored_password_hash,
};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::ApiResult;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MfaStatusDto {
    pub enabled: bool,
    pub label: Option<String>,
    pub verified_at: Option<String>,
    pub recovery_codes_remaining: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MfaEnrollResponse {
    /// Base32 seed. Shown once; the server keeps only the sealed envelope.
    pub secret_base32: String,
    pub otpauth_uri: String,
    /// Shown once. Only SHA-256 hashes are stored.
    pub recovery_codes: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MfaVerifyRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MfaVerifyResponse {
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MfaDisableRequest {
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
}

#[utoipa::path(
    get,
    path = "/v1/me/mfa",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller's MFA state (secrets are never returned)", body = MfaStatusDto),
        (status = 401, description = "Authentication required")
    )
)]
async fn get_mfa(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let factor: Option<(String, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT label, verified_at FROM user_mfa_factors \
             WHERE tenant_id = $1 AND user_id = $2 AND kind = 'totp' LIMIT 1",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let remaining: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_mfa_recovery_codes \
             WHERE tenant_id = $1 AND user_id = $2 AND used_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(match factor {
            Some((label, verified_at)) => MfaStatusDto {
                enabled: verified_at.is_some(),
                label: Some(label),
                verified_at: verified_at.map(format_iso_utc),
                recovery_codes_remaining: remaining,
            },
            None => MfaStatusDto {
                enabled: false,
                label: None,
                verified_at: None,
                recovery_codes_remaining: 0,
            },
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/me/mfa/totp/enroll",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "New TOTP seed and recovery codes, shown once", body = MfaEnrollResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn enroll_mfa_totp(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let email: Option<String> = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(principal.user_id.as_uuid())
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
        // Re-enrolling replaces the previous factor and invalidates its recovery codes.
        sqlx::query("DELETE FROM user_mfa_factors WHERE tenant_id = $1 AND user_id = $2")
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        sqlx::query("DELETE FROM user_mfa_recovery_codes WHERE tenant_id = $1 AND user_id = $2")
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;

        let secret = random_bytes::<20>();
        let secret_base32 = totp::base32_encode(&secret);
        let id = Uuid::now_v7();
        let sealed = crate::oauth_config::seal_stored_secret(
            "mfa",
            state.preview_signing_secret.as_deref(),
            principal.tenant_id,
            "user_mfa_factors",
            &id.to_string(),
            &secret_base32,
        )
        .map_err(|_| internal())?;
        sqlx::query(
            "INSERT INTO user_mfa_factors \
               (id, tenant_id, user_id, kind, label, secret_envelope) \
             VALUES ($1, $2, $3, 'totp', 'Authenticator app', $4)",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(Jsonb(&sealed))
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;

        let mut recovery_codes = Vec::with_capacity(RECOVERY_CODE_COUNT);
        for _ in 0..RECOVERY_CODE_COUNT {
            let code = totp::base32_encode(&random_bytes::<6>());
            let hash = sha256(code.as_bytes());
            sqlx::query(
                "INSERT INTO user_mfa_recovery_codes (id, tenant_id, user_id, code_hash) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .bind(&hash)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            recovery_codes.push(code);
        }
        tx.commit().await.map_err(|_| internal())?;

        let account_label = email.unwrap_or_else(|| principal.user_id.to_string());
        let otpauth_uri = format!(
            "otpauth://totp/RantAI:{}?secret={}&issuer=RantAI&algorithm=SHA1&digits=6&period=30",
            account_label.replace(' ', "%20"),
            secret_base32
        );
        Ok(Json(MfaEnrollResponse {
            secret_base32,
            otpauth_uri,
            recovery_codes,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/me/mfa/totp/verify",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = MfaVerifyRequest,
    responses(
        (status = 200, description = "Second factor confirmed", body = MfaVerifyResponse),
        (status = 400, description = "Not enrolled yet, or the code is wrong/expired"),
        (status = 401, description = "Authentication required")
    )
)]
async fn verify_mfa_totp(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<MfaVerifyRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let factor: Option<(Uuid, Jsonb<Value>)> = sqlx::query_as(
            "SELECT id, secret_envelope FROM user_mfa_factors \
             WHERE tenant_id = $1 AND user_id = $2 AND kind = 'totp' LIMIT 1",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((factor_id, envelope)) = factor else {
            return Err(field_error(
                "code",
                "not_enrolled",
                "Start authenticator setup before verifying a code.",
            ));
        };
        let secret_base32 = crate::oauth_config::open_stored_secret(
            "mfa",
            state.preview_signing_secret.as_deref(),
            principal.tenant_id,
            "user_mfa_factors",
            &factor_id.to_string(),
            &envelope.0,
        )
        .ok_or_else(internal)?;
        let secret = totp::base32_decode(&secret_base32)
            .ok_or_else(|| field_error("code", "invalid_code", "The code is not valid."))?;
        if !totp::verify(&secret, &body.code, Utc::now()) {
            return Err(field_error(
                "code",
                "invalid_code",
                "The code is not valid. Check your authenticator clock and try again.",
            ));
        }
        sqlx::query(
            "UPDATE user_mfa_factors SET verified_at = COALESCE(verified_at, now()) WHERE id = $1",
        )
        .bind(factor_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        audit(
            &mut tx,
            &principal,
            "account.mfa.enabled",
            "user_mfa_factor",
            Some(factor_id),
            json!({ "kind": "totp" }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(MfaVerifyResponse { enabled: true }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// True when `code` is either a live 6-digit TOTP or an unused recovery code (which is consumed).
async fn verify_second_factor(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    preview_signing_secret: Option<&[u8]>,
    code: &str,
) -> Result<bool, ApiError> {
    let factor: Option<(Uuid, Jsonb<Value>)> = sqlx::query_as(
        "SELECT id, secret_envelope FROM user_mfa_factors \
         WHERE tenant_id = $1 AND user_id = $2 AND kind = 'totp' LIMIT 1",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    if let Some((factor_id, envelope)) = factor {
        let opened = crate::oauth_config::open_stored_secret(
            "mfa",
            preview_signing_secret,
            principal.tenant_id,
            "user_mfa_factors",
            &factor_id.to_string(),
            &envelope.0,
        );
        if let Some(secret_base32) = opened
            && let Some(secret) = totp::base32_decode(&secret_base32)
            && totp::verify(&secret, code, Utc::now())
        {
            return Ok(true);
        }
    }
    let hash = sha256(code.trim().to_ascii_uppercase().as_bytes());
    let consumed = sqlx::query(
        "UPDATE user_mfa_recovery_codes SET used_at = now() \
         WHERE tenant_id = $1 AND user_id = $2 AND code_hash = $3 AND used_at IS NULL",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .bind(&hash)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?
    .rows_affected();
    Ok(consumed > 0)
}

#[utoipa::path(
    delete,
    path = "/v1/me/mfa",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = MfaDisableRequest,
    responses(
        (status = 204, description = "TOTP factor and recovery codes removed"),
        (status = 400, description = "Re-authentication failed or MFA is not enabled"),
        (status = 401, description = "Authentication required")
    )
)]
async fn disable_mfa(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Option<Json<MfaDisableRequest>>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let request = body.map(|Json(value)| value).unwrap_or_default();
        let mut tx = tenant_tx(&state, &principal).await?;
        let has_factor: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM user_mfa_factors \
             WHERE tenant_id = $1 AND user_id = $2 AND kind = 'totp' LIMIT 1",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        if has_factor.is_none() {
            return Err(field_error(
                "code",
                "not_enrolled",
                "Two-factor authentication is not enabled on this account.",
            ));
        }
        // Re-authenticate: a hijacked session alone must not be able to remove the second factor.
        // Accounts without a password have no second credential, so the live session is the proof.
        let Some(stored) = stored_password_hash(&mut tx, principal.user_id).await? else {
            sqlx::query("DELETE FROM user_mfa_factors WHERE tenant_id = $1 AND user_id = $2")
                .bind(principal.tenant_id.as_uuid())
                .bind(principal.user_id.as_uuid())
                .execute(tx.conn())
                .await
                .map_err(|_| internal())?;
            sqlx::query(
                "DELETE FROM user_mfa_recovery_codes WHERE tenant_id = $1 AND user_id = $2",
            )
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
            audit(
                &mut tx,
                &principal,
                "account.mfa.disabled",
                "user_mfa_factor",
                has_factor,
                json!({ "kind": "totp" }),
            )
            .await?;
            tx.commit().await.map_err(|_| internal())?;
            return Ok(StatusCode::NO_CONTENT.into_response());
        };
        let password_ok = match request.password.as_deref() {
            Some(password) if !password.is_empty() => verify_password(password, &stored)
                .await
                .map_err(|_| internal())?,
            _ => false,
        };
        let code_ok = match request
            .code
            .as_deref()
            .filter(|code| !code.trim().is_empty())
        {
            Some(code) => {
                verify_second_factor(
                    &mut tx,
                    &principal,
                    state.preview_signing_secret.as_deref(),
                    code,
                )
                .await?
            }
            None => false,
        };
        if !password_ok && !code_ok {
            return Err(field_error(
                "password",
                "reauthentication_required",
                "Confirm with your current password or a two-factor code.",
            ));
        }
        sqlx::query("DELETE FROM user_mfa_factors WHERE tenant_id = $1 AND user_id = $2")
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        sqlx::query("DELETE FROM user_mfa_recovery_codes WHERE tenant_id = $1 AND user_id = $2")
            .bind(principal.tenant_id.as_uuid())
            .bind(principal.user_id.as_uuid())
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        audit(
            &mut tx,
            &principal,
            "account.mfa.disabled",
            "user_mfa_factor",
            has_factor,
            json!({ "kind": "totp" }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_mfa, disable_mfa))
        .routes(routes!(enroll_mfa_totp))
        .routes(routes!(verify_mfa_totp))
}
