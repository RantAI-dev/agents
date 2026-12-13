//! Account self-service security: password change, linked social accounts, and personal data
//! exports. MFA lives in [`mfa`] (primitives in [`totp`]) and personal API keys in [`api_keys`];
//! each is its own file so no single module outgrows review.
//!
//! Every route authenticates through the shared transport guard, resolves the caller from the
//! session (never from the body), and runs all SQL inside a `TenantTx` pinned to
//! `(tenant_id, user_id)` so `FORCE ROW LEVEL SECURITY` backs every ownership check.
//!
//! Secrets never leave the service in clear: API keys are stored as SHA-256 hashes and returned
//! once, TOTP seeds are sealed with AES-256-GCM bound to `(tenant, user_mfa_factors, id,
//! secret_envelope)`, recovery codes are stored as SHA-256 hashes, and exports contain no password
//! hash, API key, or MFA material.

pub mod api_keys;
pub mod mfa;
pub mod totp;

use agents_auth::password::{hash_password, verify_password};
use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_kernel::{ApiError, ErrorCode, FieldError, UserId, format_iso_utc};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Duration, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::types::Json as Jsonb;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::ApiResult;

const MIN_PASSWORD_CHARS: usize = 10;
const MAX_PASSWORD_CHARS: usize = 1024;
/// Recovery codes issued per enrollment; shared with the MFA module.
pub(super) const RECOVERY_CODE_COUNT: usize = 8;
const EXPORT_TTL_HOURS: i64 = 24;

pub fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(change_password))
        .routes(routes!(list_linked_accounts))
        .routes(routes!(unlink_linked_account))
        .routes(routes!(list_exports, create_export))
        .routes(routes!(download_export))
        .merge(api_keys::router())
        .merge(mfa::router())
}

pub(super) fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

pub(super) fn field_error(field: &str, code: &'static str, message: &str) -> ApiError {
    ApiError::invalid(vec![FieldError::new(field, code, message)])
}

/// Appends one audit row in the caller's transaction. Callers pass labels only, never secrets.
async fn audit(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    action: &str,
    resource_kind: &str,
    resource_id: Option<Uuid>,
    metadata: Value,
) -> Result<(), ApiError> {
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(principal.user_id),
            action: action.to_owned(),
            resource_kind: resource_kind.to_owned(),
            resource_id,
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata,
        },
    )
    .await
    .map_err(|_| internal())?;
    Ok(())
}

/// Random bytes from the OS CSPRNG.
pub(super) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut out);
    out
}

pub(super) fn sha256(value: &[u8]) -> Vec<u8> {
    Sha256::digest(value).to_vec()
}

/// Reads the caller's stored Argon2 hash, if the account has a password at all.
async fn stored_password_hash(
    tx: &mut TenantTx<'_>,
    user_id: UserId,
) -> Result<Option<String>, ApiError> {
    let hash: Option<Option<String>> =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = $1")
            .bind(user_id.as_uuid())
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?;
    Ok(hash.flatten())
}

// ---------------------------------------------------------------------------
// Password change
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangePasswordResponse {
    pub ok: bool,
    pub revoked_other_sessions: i64,
}

#[utoipa::path(
    post,
    path = "/v1/me/password",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = ChangePasswordRequest,
    responses(
        (status = 200, description = "Password changed and every other session revoked", body = ChangePasswordResponse),
        (status = 400, description = "Wrong current password, no password set, or new password too short"),
        (status = 401, description = "Authentication required")
    )
)]
async fn change_password(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.new_password.chars().count() < MIN_PASSWORD_CHARS
            || body.new_password.chars().count() > MAX_PASSWORD_CHARS
        {
            return Err(field_error(
                "newPassword",
                "too_short",
                "The new password must contain at least 10 characters.",
            ));
        }
        if body.current_password.is_empty() {
            return Err(field_error(
                "currentPassword",
                "required",
                "Enter your current password.",
            ));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        let Some(stored) = stored_password_hash(&mut tx, principal.user_id).await? else {
            return Err(field_error(
                "currentPassword",
                "no_password_set",
                "This account signs in with a linked provider; set a password before changing one.",
            ));
        };
        let matches = verify_password(&body.current_password, &stored)
            .await
            .map_err(|_| internal())?;
        if !matches {
            return Err(field_error(
                "currentPassword",
                "invalid_password",
                "The current password is not correct.",
            ));
        }
        let new_hash = hash_password(&body.new_password)
            .await
            .map_err(|_| internal())?;
        // SECURITY DEFINER helper from 0023: the only write path to `users.password_hash`.
        sqlx::query("SELECT change_user_password($1, $2)")
            .bind(principal.user_id.as_uuid())
            .bind(&new_hash)
            .execute(tx.conn())
            .await
            .map_err(|_| internal())?;
        // A changed password invalidates every other device; the caller's own session survives.
        let revoked = sqlx::query(
            "UPDATE user_sessions SET family_revoked_at = now(), updated_at = now() \
             WHERE tenant_id = $1 AND user_id = $2 AND id <> $3 AND family_revoked_at IS NULL",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(principal.session_id.as_uuid())
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        let revoked_other_sessions = i64::try_from(revoked).unwrap_or(i64::MAX);
        audit(
            &mut tx,
            &principal,
            "account.password.changed",
            "user",
            Some(principal.user_id.as_uuid()),
            json!({ "revokedOtherSessions": revoked_other_sessions }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(ChangePasswordResponse {
            ok: true,
            revoked_other_sessions,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

// ---------------------------------------------------------------------------
// Linked social accounts
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkedSocialAccountDto {
    pub provider: String,
    pub verified_email: Option<String>,
    pub is_private_relay: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkedAccountsResponse {
    pub has_password: bool,
    pub social: Vec<LinkedSocialAccountDto>,
}

#[utoipa::path(
    get,
    path = "/v1/me/linked-accounts",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Password state plus linked social identities", body = LinkedAccountsResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_linked_accounts(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let has_password = stored_password_hash(&mut tx, principal.user_id)
            .await?
            .is_some();
        // SECURITY DEFINER from 0023: `social_identities` is global and revoked from `rantai_app`.
        let rows = sqlx::query_as::<_, (String, Option<String>, bool, DateTime<Utc>)>(
            "SELECT provider, verified_email, is_private_relay, created_at \
             FROM list_user_social_identities($1)",
        )
        .bind(principal.user_id.as_uuid())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(LinkedAccountsResponse {
            has_password,
            social: rows
                .into_iter()
                .map(|row| LinkedSocialAccountDto {
                    provider: row.0,
                    verified_email: row.1,
                    is_private_relay: row.2,
                    created_at: format_iso_utc(row.3),
                })
                .collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    delete,
    path = "/v1/me/linked-accounts/{provider}",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("provider" = String, Path, description = "google | apple | github")),
    responses(
        (status = 204, description = "Provider unlinked"),
        (status = 400, description = "Refused: this is the account's only way to sign in"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Provider is not linked to this caller")
    )
)]
async fn unlink_linked_account(
    State(state): State<AppState>,
    Path(provider): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let provider = provider.trim().to_ascii_lowercase();
        if provider.is_empty() || provider.chars().count() > 32 {
            return Err(ApiError::new(ErrorCode::NotFound));
        }
        let mut tx = tenant_tx(&state, &principal).await?;
        // The guard lives in SQL so every caller gets the same lockout protection.
        let outcome: String = sqlx::query_scalar("SELECT unlink_user_social_identity($1, $2)")
            .bind(principal.user_id.as_uuid())
            .bind(&provider)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
        match outcome.as_str() {
            "unlinked" => {
                audit(
                    &mut tx,
                    &principal,
                    "account.social.unlinked",
                    "social_identity",
                    None,
                    json!({ "provider": provider }),
                )
                .await?;
                tx.commit().await.map_err(|_| internal())?;
                Ok(StatusCode::NO_CONTENT.into_response())
            }
            "last_auth_method" => {
                tx.rollback().await.map_err(|_| internal())?;
                Err(field_error(
                    "provider",
                    "last_auth_method",
                    "Set a password before unlinking your only sign-in method.",
                ))
            }
            _ => {
                tx.rollback().await.map_err(|_| internal())?;
                Err(ApiError::new(ErrorCode::NotFound))
            }
        }
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

// ---------------------------------------------------------------------------
// Personal data exports
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DataExportDto {
    pub id: Uuid,
    pub status: String,
    pub expires_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DataExportsResponse {
    pub data: Vec<DataExportDto>,
}

/// One personalization row as read for the export snapshot.
type ExportPersonalizationRow = (
    String,
    String,
    String,
    String,
    bool,
    bool,
    bool,
    bool,
    Jsonb<Value>,
);

/// Builds the tenant- and user-scoped export snapshot.
///
/// Deliberately excluded: `users.password_hash`, API key hashes, MFA seeds and recovery hashes,
/// and any other tenant member's data.
async fn build_export_payload(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
) -> Result<Value, ApiError> {
    let profile: Option<(String, String, String, String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT u.email, u.display_name, t.name, tm.role_slug, \
                COALESCE(p.nickname, ''), u.created_at \
         FROM users u \
         JOIN tenants t ON t.id = $2 \
         JOIN tenant_memberships tm ON tm.tenant_id = t.id AND tm.user_id = u.id \
         LEFT JOIN user_personalization p ON p.tenant_id = t.id AND p.user_id = u.id \
         WHERE u.id = $1",
    )
    .bind(principal.user_id.as_uuid())
    .bind(principal.tenant_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let profile_json = profile.map_or(Value::Null, |row| {
        json!({
            "email": row.0,
            "displayName": row.1,
            "tenantName": row.2,
            "roleSlug": row.3,
            "nickname": row.4,
            "accountCreatedAt": format_iso_utc(row.5),
        })
    });

    let personalization: Option<ExportPersonalizationRow> = sqlx::query_as(
        "SELECT display_role, style_preferences, nickname, work_type, memory_enabled, \
                    memory_paused, reference_past_chats_enabled, sensitive_topics_enabled, \
                    preferences_json \
             FROM user_personalization WHERE tenant_id = $1 AND user_id = $2",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let personalization_json = personalization.map_or(Value::Null, |row| {
        json!({
            "displayRole": row.0,
            "stylePreferences": row.1,
            "nickname": row.2,
            "workType": row.3,
            "memoryEnabled": row.4,
            "memoryPaused": row.5,
            "referencePastChatsEnabled": row.6,
            "sensitiveTopicsEnabled": row.7,
            "preferences": row.8.0,
        })
    });

    let memories = sqlx::query_as::<_, (String, String, String, String, DateTime<Utc>)>(
        "SELECT title, section, summary, content, updated_at FROM memory_entries \
         WHERE tenant_id = $1 AND user_id = $2 AND superseded_at IS NULL \
         ORDER BY updated_at DESC, id DESC LIMIT 1000",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?
    .into_iter()
    .map(|row| {
        json!({
            "title": row.0,
            "section": row.1,
            "summary": row.2,
            "content": row.3,
            "updatedAt": format_iso_utc(row.4),
        })
    })
    .collect::<Vec<_>>();

    let chat_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM chat_sessions \
         WHERE tenant_id = $1 AND user_id = $2 AND deleted_at IS NULL",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    // Incognito sessions are excluded: they are deliberately unindexed and must not resurface here.
    let chat_titles = sqlx::query_scalar::<_, String>(
        "SELECT title FROM chat_sessions \
         WHERE tenant_id = $1 AND user_id = $2 AND deleted_at IS NULL AND NOT is_incognito \
         ORDER BY updated_at DESC, id DESC LIMIT 200",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;

    let social = sqlx::query_as::<_, (String, Option<String>, bool, DateTime<Utc>)>(
        "SELECT provider, verified_email, is_private_relay, created_at \
         FROM list_user_social_identities($1)",
    )
    .bind(principal.user_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?
    .into_iter()
    .map(|row| {
        json!({
            "provider": row.0,
            "verifiedEmail": row.1,
            "isPrivateRelay": row.2,
            "createdAt": format_iso_utc(row.3),
        })
    })
    .collect::<Vec<_>>();

    let consent = sqlx::query_as::<_, (String, bool, DateTime<Utc>)>(
        "SELECT consent_kind, granted, created_at FROM consent_events \
         WHERE tenant_id = $1 AND user_id = $2 \
         ORDER BY created_at DESC, id DESC LIMIT 200",
    )
    .bind(principal.tenant_id.as_uuid())
    .bind(principal.user_id.as_uuid())
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?
    .into_iter()
    .map(|row| {
        json!({
            "consentKind": row.0,
            "granted": row.1,
            "createdAt": format_iso_utc(row.2),
        })
    })
    .collect::<Vec<_>>();

    Ok(json!({
        "generatedAt": format_iso_utc(Utc::now()),
        "profile": profile_json,
        "personalization": personalization_json,
        "memories": memories,
        "chats": { "count": chat_count, "titles": chat_titles },
        "linkedAccounts": social,
        "consentHistory": consent,
    }))
}

#[utoipa::path(
    get,
    path = "/v1/me/exports",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 200, description = "Caller's data exports", body = DataExportsResponse),
        (status = 401, description = "Authentication required")
    )
)]
async fn list_exports(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let rows = sqlx::query_as::<_, (Uuid, String, DateTime<Utc>, DateTime<Utc>)>(
            "SELECT id, \
                    CASE WHEN expires_at <= now() THEN 'expired' ELSE status END, \
                    expires_at, created_at \
             FROM user_data_exports \
             WHERE tenant_id = $1 AND user_id = $2 \
             ORDER BY created_at DESC, id DESC LIMIT 50",
        )
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_all(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(DataExportsResponse {
            data: rows
                .into_iter()
                .map(|row| DataExportDto {
                    id: row.0,
                    status: row.1,
                    expires_at: format_iso_utc(row.2),
                    created_at: format_iso_utc(row.3),
                })
                .collect(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    post,
    path = "/v1/me/exports",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses(
        (status = 201, description = "Export built and available for 24 hours", body = DataExportDto),
        (status = 401, description = "Authentication required")
    )
)]
async fn create_export(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let payload = build_export_payload(&mut tx, &principal).await?;
        let id = Uuid::now_v7();
        let expires_at = Utc::now() + Duration::hours(EXPORT_TTL_HOURS);
        let row = sqlx::query_as::<_, (Uuid, String, DateTime<Utc>, DateTime<Utc>)>(
            "INSERT INTO user_data_exports \
               (id, tenant_id, user_id, status, payload_json, expires_at) \
             VALUES ($1, $2, $3, 'ready', $4, $5) \
             RETURNING id, status, expires_at, created_at",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .bind(Jsonb(&payload))
        .bind(expires_at)
        .fetch_one(tx.conn())
        .await
        .map_err(|_| internal())?;
        audit(
            &mut tx,
            &principal,
            "account.export.created",
            "user_data_export",
            Some(id),
            json!({ "expiresAt": format_iso_utc(expires_at) }),
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((
            StatusCode::CREATED,
            Json(DataExportDto {
                id: row.0,
                status: row.1,
                expires_at: format_iso_utc(row.2),
                created_at: format_iso_utc(row.3),
            }),
        )
            .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

#[utoipa::path(
    get,
    path = "/v1/me/exports/{id}/download",
    tag = "identity",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Data export UUID")),
    responses(
        (status = 200, description = "Export snapshot as JSON attachment"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Export not found for this caller or already expired")
    )
)]
async fn download_export(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        let row: Option<(Jsonb<Value>, DateTime<Utc>)> = sqlx::query_as(
            "SELECT payload_json, expires_at FROM user_data_exports \
             WHERE id = $1 AND tenant_id = $2 AND user_id = $3 AND expires_at > now()",
        )
        .bind(id)
        .bind(principal.tenant_id.as_uuid())
        .bind(principal.user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await
        .map_err(|_| internal())?;
        let Some((payload, _expires_at)) = row else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        tx.commit().await.map_err(|_| internal())?;
        let body = serde_json::to_vec(&payload.0).map_err(|_| internal())?;
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"rantai-export-{id}.json\""),
            )
            .header(header::CACHE_CONTROL, "private, no-store")
            .body(Body::from(body))
            .map_err(|_| internal())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}
