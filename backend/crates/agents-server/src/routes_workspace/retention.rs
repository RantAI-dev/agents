//! The retained copy of a retracted answer (`docs/design/decision-engine.md` §4.3 step 4, §10
//! decision 3).
//!
//! `AiPolicy.retracted_retention` is the admin's promise about a withdrawn answer: keep nothing,
//! keep a keyed digest, or keep the text sealed for 30 days behind `audit.read`. This module is
//! what makes that promise true. The write runs inside the same tenant transaction as the
//! tombstone, and the read is the admin route below.
//!
//! Two rules the types cannot express, so they are stated here:
//!
//! * The retained text is the text the user would otherwise have received: the answer after L0
//!   masking, or the masked prompt when the turn was refused before an answer existed. It never
//!   reaches a model, a log line, `decision_events` or `usage_events`, and the only way out of the
//!   table is the audit read.
//! * Incognito is absolute. No tenant policy can turn a chat that promises not to remember into one
//!   that keeps a copy, so the incognito check comes before the retention branch and cannot be
//!   configured away.
//!
//! The digest is HMAC-SHA256 under a key derived from the server secret and the tenant id, never a
//! bare SHA-256: a short answer is a few guesses away from a plain digest, so the digest has to be
//! keyed to be worth storing. The sealed envelope binds `(tenant_id, retracted_answers, message_id,
//! sealed_content)` in its AAD, so a ciphertext moved to another tenant or message fails to open.

use agents_auth::sessions::Principal;
use agents_core::ai_policy::RetractedRetention;
use agents_core::authz::AuthzDecision;
use agents_db::TenantTx;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, RbacStore};
use agents_db::retracted::{
    RetainedContent, RetractedAnswer, RetractedAnswerInsert, RetractedAnswerStore,
};
use agents_kernel::{ApiError, ErrorCode, TenantId, format_iso_utc};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tracing::instrument;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::common::{ApiResult, internal};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};

type HmacSha256 = Hmac<Sha256>;

/// Purpose string that keeps this sealed column on its own key (`oauth_config::envelope_ring`).
const RETENTION_PURPOSE: &str = "retracted";
/// The table named in the sealed content's AAD.
const RETENTION_TABLE: &str = "retracted_answers";
/// The column named in the sealed content's AAD.
const RETENTION_COLUMN: &str = "sealed_content";

/// Domain prefix of the key-derivation HMAC (server secret → per-tenant key).
const KEY_DOMAIN: &[u8] = b"rantai-retracted-key-v1\x00";
/// Domain prefix of the content HMAC, so the two uses of the same primitive cannot collide.
const HMAC_DOMAIN: &[u8] = b"rantai-retracted-hmac-v1\x00";

/// One retained row with its crypto already applied.
pub(crate) struct RetainedRow {
    pub message_id: Uuid,
    pub reason_code: String,
    pub retention: RetainedContent,
    pub content_hmac: [u8; 32],
    pub sealed_content: Option<serde_json::Value>,
}

impl RetainedRow {
    fn as_insert(&self) -> RetractedAnswerInsert<'_> {
        RetractedAnswerInsert {
            message_id: self.message_id,
            reason_code: &self.reason_code,
            retention: self.retention,
            content_hmac: &self.content_hmac,
            sealed_content: self.sealed_content.as_ref(),
        }
    }
}

/// The row to keep for one retracted answer, or `None` when nothing is kept.
///
/// Runs the hashing and sealing, so the transaction that writes the tombstone only has to insert.
/// The incognito check is here, not in the caller, so no future call site can forget it.
///
/// # Errors
/// Returns `()` when the server has no usable key material, which must fail the write rather than
/// store an unreadable row or skip a promise the admin was shown.
#[instrument(skip_all)]
pub(crate) fn prepare(
    state: &AppState,
    tenant_id: TenantId,
    retention: RetractedRetention,
    is_incognito: bool,
    message_id: Uuid,
    reason_code: &str,
    text: &str,
) -> Result<Option<RetainedRow>, ()> {
    if is_incognito {
        return Ok(None);
    }
    let retention = match retention {
        RetractedRetention::None => return Ok(None),
        RetractedRetention::Hash => RetainedContent::Hash,
        RetractedRetention::Encrypted => RetainedContent::Encrypted,
    };
    let material =
        crate::oauth_config::configured_secret_material(state.preview_signing_secret.as_deref());
    let content_hmac = content_hmac(&material, tenant_id, text).map_err(|()| {
        tracing::error!("deriving the retracted-answer digest failed");
    })?;
    let sealed_content = match retention {
        RetainedContent::Hash => None,
        RetainedContent::Encrypted => Some(
            crate::oauth_config::seal_column(
                RETENTION_PURPOSE,
                state.preview_signing_secret.as_deref(),
                tenant_id,
                RETENTION_TABLE,
                &message_id.to_string(),
                RETENTION_COLUMN,
                text,
            )
            .map_err(|error| {
                tracing::error!(?error, "sealing a retracted answer failed");
            })?,
        ),
    };
    Ok(Some(RetainedRow {
        message_id,
        reason_code: reason_code.to_owned(),
        retention,
        content_hmac,
        sealed_content,
    }))
}

/// Writes one prepared row inside the caller's tenant transaction.
///
/// # Errors
/// Returns `()` when the insert fails; the caller fails the turn, because a tombstone without the
/// retained copy it promised would be a silent downgrade of the tenant's setting.
#[instrument(skip_all)]
pub(crate) async fn store(tx: &mut TenantTx<'_>, row: &RetainedRow) -> Result<(), ()> {
    RetractedAnswerStore::insert(tx, &row.as_insert())
        .await
        .map_err(|error| {
            tracing::error!(error = %error, "writing a retained answer failed");
        })
}

/// The tenant's digest key, derived from the server secret with HMAC-SHA256 as the KDF.
///
/// One key per tenant is what makes two tenants with the same text produce different digests even
/// though both are keyed with the same configured secret.
fn tenant_hmac_key(material: &[u8], tenant_id: TenantId) -> Result<[u8; 32], ()> {
    let mut mac = HmacSha256::new_from_slice(material).map_err(|_| ())?;
    mac.update(KEY_DOMAIN);
    mac.update(tenant_id.to_string().as_bytes());
    copy_digest(mac)
}

/// HMAC-SHA256 of `text` under the tenant's derived key.
fn content_hmac(material: &[u8], tenant_id: TenantId, text: &str) -> Result<[u8; 32], ()> {
    let key = tenant_hmac_key(material, tenant_id)?;
    let mut mac = HmacSha256::new_from_slice(&key).map_err(|_| ())?;
    mac.update(HMAC_DOMAIN);
    mac.update(text.as_bytes());
    copy_digest(mac)
}

/// Finishes the MAC into a fixed 32-byte array.
fn copy_digest(mac: HmacSha256) -> Result<[u8; 32], ()> {
    let bytes = mac.finalize().into_bytes();
    let mut out = [0_u8; 32];
    if bytes.len() != out.len() {
        return Err(());
    }
    out.copy_from_slice(bytes.as_slice());
    Ok(out)
}

fn policy_retention(stored: RetainedContent) -> RetractedRetention {
    match stored {
        RetainedContent::Hash => RetractedRetention::Hash,
        RetainedContent::Encrypted => RetractedRetention::Encrypted,
    }
}

fn open_content(state: &AppState, tenant_id: TenantId, row: &RetractedAnswer) -> Option<String> {
    let sealed = row.sealed_content.as_ref()?;
    crate::oauth_config::open_column(
        RETENTION_PURPOSE,
        state.preview_signing_secret.as_deref(),
        tenant_id,
        RETENTION_TABLE,
        &row.message_id.to_string(),
        RETENTION_COLUMN,
        sealed,
    )
}

/// The audit-log read permission, shared by `GET /v1/admin/audit-events` and this read.
///
/// # Errors
/// Returns 403 when the caller lacks `audit.read` and 500 when the authorization store fails.
pub(crate) async fn authorize_audit_read(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
) -> Result<(), ApiError> {
    let authz = RbacStore::authorize(
        tx,
        &AuthzRequest {
            user_id: principal.user_id,
            feature_key: "audit".to_owned(),
            permission: "audit.read".to_owned(),
            resource_kind: "tenant".to_owned(),
            resource_id: principal.tenant_id.as_uuid(),
            required_level: AccessLevel::Admin,
            target_org_unit_id: None,
        },
    )
    .await;
    match authz {
        Ok(AuthzDecision::Allow) => Ok(()),
        Ok(AuthzDecision::DenyForbidden | AuthzDecision::DenyNotFound) => {
            Err(ApiError::new(ErrorCode::PermissionDenied))
        }
        Err(_) => Err(internal()),
    }
}

/// One retained answer as an audit reader sees it. `content` is present only for the encrypted
/// mode, which is the only mode that kept the text at all.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RetractedAnswerDto {
    pub message_id: Uuid,
    pub reason_code: String,
    /// `hash` or `encrypted`. `none` writes no row, so no response can carry it.
    pub retention: RetractedRetention,
    pub created_at: String,
    pub expires_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

impl RetractedAnswerDto {
    fn from_stored(row: &RetractedAnswer, content: Option<String>) -> Self {
        Self {
            message_id: row.message_id,
            reason_code: row.reason_code.clone(),
            retention: policy_retention(row.retention),
            created_at: format_iso_utc(row.created_at),
            expires_at: format_iso_utc(row.expires_at),
            content,
        }
    }
}

/// Reads the text a tenant kept for one retracted answer, if it kept any and it has not expired.
///
/// An expired row, a missing row and another tenant's message are all `404`: the row-level policy
/// scopes the read, and the read window is part of the query so the sweeper is never what makes a
/// stale copy unreadable.
#[utoipa::path(
    get,
    path = "/v1/admin/audit/retracted/{messageId}",
    tag = "admin",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("messageId" = Uuid, Path, description = "Withdrawn assistant message UUID v7")),
    responses(
        (status = 200, description = "What was kept for the withdrawn answer", body = RetractedAnswerDto),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "The caller cannot read the audit log"),
        (status = 404, description = "No unexpired retained answer for this message")
    )
)]
async fn get_retracted_answer(
    State(state): State<AppState>,
    Path(message_id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let mut tx = tenant_tx(&state, &principal).await?;
        authorize_audit_read(&mut tx, &principal).await?;
        let row = RetractedAnswerStore::get(&mut tx, message_id)
            .await
            .map_err(|error| {
                tracing::error!(error = %error, "reading a retained answer failed");
                internal()
            })?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;
        let content = match row.retention {
            // The hash mode kept no text; its digest is the whole record.
            RetainedContent::Hash => None,
            RetainedContent::Encrypted => Some(
                open_content(&state, principal.tenant_id, &row).ok_or_else(|| {
                    tracing::error!(
                        message_id = %row.message_id,
                        "opening a retained answer failed"
                    );
                    internal()
                })?,
            ),
        };
        record_read(&mut tx, principal.user_id, &row, content.is_some()).await?;
        let dto = RetractedAnswerDto::from_stored(&row, content);
        tx.commit().await.map_err(|_| internal())?;
        Ok(Json(dto).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

/// Records who read which retained answer. The row never carries the text: the audit log names the
/// action and the message, and the retained answer itself stays the only copy.
async fn record_read(
    tx: &mut TenantTx<'_>,
    actor: agents_kernel::UserId,
    row: &RetractedAnswer,
    opened: bool,
) -> Result<(), ApiError> {
    AuditStore::record(
        tx,
        &AuditRecordInput {
            actor_user_id: Some(actor),
            action: "audit.retracted_answer.read".to_owned(),
            resource_kind: "chat_message".to_owned(),
            resource_id: Some(row.message_id),
            outcome: AuditOutcome::Allowed,
            ip_addr: None,
            request_id: request_id::current(),
            metadata: serde_json::json!({
                "retention": row.retention.as_str(),
                "reasonCode": row.reason_code,
                "contentOpened": opened,
            }),
        },
    )
    .await
    .map(|_| ())
    .map_err(|error| {
        tracing::error!(error = %error, "recording the retained-answer read failed");
        internal()
    })
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(get_retracted_answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_digest_is_keyed_and_tenant_bound() -> Result<(), Box<dyn std::error::Error>> {
        let material = b"unit-test-server-secret-0123456789";
        let tenant = TenantId::new();
        let other = TenantId::new();
        let first =
            content_hmac(material, tenant, "identical text").map_err(|()| "digest failed")?;
        let again =
            content_hmac(material, tenant, "identical text").map_err(|()| "digest failed")?;
        let elsewhere =
            content_hmac(material, other, "identical text").map_err(|()| "digest failed")?;
        let different_secret = content_hmac(b"another-secret", tenant, "identical text")
            .map_err(|()| "digest failed")?;
        assert_eq!(first, again, "the digest is deterministic within a tenant");
        assert_ne!(
            first, elsewhere,
            "the same text under two tenants must not share a digest"
        );
        assert_ne!(
            first, different_secret,
            "the digest must depend on the server secret, not only the text"
        );
        Ok(())
    }

    #[test]
    fn none_and_incognito_keep_nothing() -> Result<(), Box<dyn std::error::Error>> {
        let state = AppState::default();
        let tenant = TenantId::new();
        let none = prepare(
            &state,
            tenant,
            RetractedRetention::None,
            false,
            Uuid::now_v7(),
            "pii_output",
            "the withdrawn answer",
        )
        .map_err(|()| "prepare failed")?;
        let incognito = prepare(
            &state,
            tenant,
            RetractedRetention::Encrypted,
            true,
            Uuid::now_v7(),
            "pii_output",
            "the withdrawn answer",
        )
        .map_err(|()| "prepare failed")?;
        assert!(none.is_none(), "retention=none must keep no row");
        assert!(
            incognito.is_none(),
            "an incognito chat keeps no row whatever the policy says"
        );
        Ok(())
    }

    #[test]
    fn the_sealed_row_opens_only_with_its_own_tenant_and_message()
    -> Result<(), Box<dyn std::error::Error>> {
        let state = AppState {
            preview_signing_secret: Some(std::sync::Arc::from(
                b"unit-test-server-secret-0123456789".as_slice(),
            )),
            ..AppState::default()
        };
        let tenant = TenantId::new();
        let message_id = Uuid::now_v7();
        let row = prepare(
            &state,
            tenant,
            RetractedRetention::Encrypted,
            false,
            message_id,
            "pii_output",
            "the withdrawn answer",
        )
        .map_err(|()| "prepare failed")?
        .ok_or("encrypted mode must produce a row")?;
        let sealed = row
            .sealed_content
            .as_ref()
            .ok_or("encrypted mode must seal the text")?;
        let stored = RetractedAnswer {
            message_id,
            reason_code: row.reason_code.clone(),
            retention: row.retention,
            sealed_content: Some(sealed.clone()),
            created_at: chrono::Utc::now(),
            expires_at: chrono::Utc::now(),
        };
        assert_eq!(
            open_content(&state, tenant, &stored).as_deref(),
            Some("the withdrawn answer")
        );
        // The AAD names the row: the same ciphertext under another message is not this row's text.
        let mut elsewhere = stored.clone();
        elsewhere.message_id = Uuid::now_v7();
        assert_eq!(open_content(&state, tenant, &elsewhere), None);
        assert_eq!(
            open_content(&state, TenantId::new(), &stored),
            None,
            "a ciphertext must not open under another tenant"
        );
        Ok(())
    }
}
