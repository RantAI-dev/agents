//! Short-lived, fact-bound confirmation tokens for widening audience and destructive asset actions
//! (spec §3, §6, §7). The first call returns `409 approval_required` with the impact summary and a
//! token bound to the actor, exact asset revision, action, destination, audience fingerprint and
//! impact facts. A stale or mismatched token is refused with a fresh token.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use agents_storage::sha256_hex;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use uuid::Uuid;

use super::dto::internal;
use crate::AppState;

type HmacSha256 = Hmac<Sha256>;

const APPROVAL_DOMAIN: &str = "rantai-asset-approval-v1";
/// How long one confirmation token stays valid.
pub(crate) const CONFIRM_TTL_SECONDS: i64 = 300;

/// Canonical facts bound into one confirmation token.
#[derive(Debug, Clone)]
pub(crate) struct ConfirmFacts {
    pub tenant_id: Uuid,
    pub actor_user_id: Uuid,
    pub action: &'static str,
    pub asset_id: Uuid,
    pub asset_revision: i32,
    pub destination: String,
    pub audience_fingerprint: String,
    /// `(count name, value)` pairs included in the signed facts.
    pub impact_counts: Vec<(&'static str, i64)>,
    pub affected_artifact_ids: Vec<Uuid>,
}

impl ConfirmFacts {
    #[allow(
        clippy::too_many_arguments,
        reason = "one argument per fact bound into the confirmation token"
    )]
    pub(crate) fn from_principal(
        principal: &Principal,
        action: &'static str,
        asset_id: Uuid,
        asset_revision: i32,
        destination: String,
        audience_fingerprint: String,
        impact_counts: Vec<(&'static str, i64)>,
        affected_artifact_ids: Vec<Uuid>,
    ) -> Self {
        Self {
            tenant_id: principal.tenant_id.as_uuid(),
            actor_user_id: principal.user_id.as_uuid(),
            action,
            asset_id,
            asset_revision,
            destination,
            audience_fingerprint,
            impact_counts,
            affected_artifact_ids,
        }
    }

    fn canonical(&self, expiry_unix: i64) -> String {
        let mut impacts = self.impact_counts.clone();
        impacts.sort_unstable();
        let mut artifacts = self.affected_artifact_ids.clone();
        artifacts.sort_unstable();
        json!([
            APPROVAL_DOMAIN,
            self.tenant_id.to_string(),
            self.actor_user_id.to_string(),
            self.action,
            self.asset_id.to_string(),
            self.asset_revision,
            self.destination,
            self.audience_fingerprint,
            expiry_unix,
            impacts
                .iter()
                .map(|(name, count)| json!([name, count]))
                .collect::<Vec<_>>(),
            artifacts
                .iter()
                .map(Uuid::to_string)
                .collect::<Vec<String>>(),
        ])
        .to_string()
    }
}

fn signing_key(state: &AppState) -> Vec<u8> {
    crate::oauth_config::configured_secret_material(state.preview_signing_secret.as_deref())
}

fn mac_for(state: &AppState, canonical: &str) -> Result<HmacSha256, ApiError> {
    let key = signing_key(state);
    let mut mac = HmacSha256::new_from_slice(&key).map_err(|_| internal())?;
    mac.update(canonical.as_bytes());
    Ok(mac)
}

pub(crate) fn issue_confirm_token(
    state: &AppState,
    facts: &ConfirmFacts,
    now: DateTime<Utc>,
) -> Result<(String, DateTime<Utc>), ApiError> {
    let expires_at = now + TimeDelta::seconds(CONFIRM_TTL_SECONDS);
    let expiry_unix = expires_at.timestamp();
    let mac = mac_for(state, &facts.canonical(expiry_unix))?;
    let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok((format!("v1.{expiry_unix}.{signature}"), expires_at))
}

pub(crate) fn verify_confirm_token(
    state: &AppState,
    facts: &ConfirmFacts,
    token: &str,
    now: DateTime<Utc>,
) -> bool {
    let mut parts = token.split('.');
    if parts.next() != Some("v1") {
        return false;
    }
    let Some(expiry_unix) = parts.next().and_then(|raw| raw.parse::<i64>().ok()) else {
        return false;
    };
    let Some(signature) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let now_unix = now.timestamp();
    if expiry_unix <= now_unix || expiry_unix > now_unix.saturating_add(CONFIRM_TTL_SECONDS) {
        return false;
    }
    let Ok(signature) = URL_SAFE_NO_PAD.decode(signature) else {
        return false;
    };
    let Ok(mac) = mac_for(state, &facts.canonical(expiry_unix)) else {
        return false;
    };
    mac.verify_slice(&signature).is_ok()
}

pub(crate) fn approval_required(
    state: &AppState,
    facts: &ConfirmFacts,
    mut details: Value,
    now: DateTime<Utc>,
) -> ApiError {
    let Ok((token, expires_at)) = issue_confirm_token(state, facts, now) else {
        return internal();
    };
    if let Some(object) = details.as_object_mut() {
        object.insert("confirmToken".to_owned(), json!(token));
        object.insert("expiresAt".to_owned(), json!(format_iso_utc(expires_at)));
        object.insert("expiresInSeconds".to_owned(), json!(CONFIRM_TTL_SECONDS));
        object.insert("action".to_owned(), json!(facts.action));
    }
    ApiError::new(ErrorCode::ApprovalRequired)
        .message("Confirm the reviewed audience and impact with the returned token.")
        .details(details)
}

/// Whether a supplied token matches the current facts; blank tokens are absent.
pub(crate) fn token_matches(
    state: &AppState,
    facts: &ConfirmFacts,
    token: Option<&str>,
    now: DateTime<Utc>,
) -> bool {
    token
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some_and(|value| verify_confirm_token(state, facts, value, now))
}

/// The current project audience fingerprint and its safe summary.
pub(crate) async fn project_audience(
    tx: &mut TenantTx<'_>,
    project_id: Uuid,
) -> Result<(String, Value), ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let owner_user_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT owner_user_id FROM projects \
         WHERE tenant_id = $1 AND id = $2 AND deleted_at IS NULL",
    )
    .bind(tenant)
    .bind(project_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    let Some(owner_user_id) = owner_user_id else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    let grants: Vec<(String, Uuid, String)> = sqlx::query_as(
        "SELECT principal_kind, principal_id, access_level FROM resource_grants \
         WHERE tenant_id = $1 AND resource_kind = 'project' AND resource_id = $2 \
         ORDER BY principal_kind, principal_id, access_level",
    )
    .bind(tenant)
    .bind(project_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let canonical = json!([
        "project-audience-v1",
        project_id.to_string(),
        owner_user_id.to_string(),
        grants
            .iter()
            .map(|(kind, id, level)| json!([kind, id.to_string(), level]))
            .collect::<Vec<_>>(),
    ])
    .to_string();
    let fingerprint = sha256_hex(canonical.as_bytes());
    let summary = json!({
        "kind": "project",
        "projectId": project_id,
        "ownerUserId": owner_user_id,
        "fingerprint": fingerprint,
        "grantCount": grants.len(),
        "grants": grants
            .iter()
            .map(|(kind, id, level)| json!({
                "principalKind": kind,
                "principalId": id,
                "accessLevel": level,
            }))
            .collect::<Vec<_>>(),
    });
    Ok((fingerprint, summary))
}

/// The current audience fingerprint for an asset from its live chat and project bindings.
pub(crate) async fn asset_audience(
    tx: &mut TenantTx<'_>,
    asset_id: Uuid,
) -> Result<(String, Value), ApiError> {
    let tenant = tx.tenant_id().as_uuid();
    let chat_rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT b.chat_id, s.user_id, b.allowed_use FROM asset_bindings b \
         JOIN chat_sessions s ON s.tenant_id = b.tenant_id AND s.id = b.chat_id \
         WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'chat_message' \
           AND b.revoked_at IS NULL AND s.deleted_at IS NULL \
           AND (s.expires_at IS NULL OR s.expires_at > now()) \
         ORDER BY b.chat_id, s.user_id, b.allowed_use",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?;
    let project_ids: Vec<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT DISTINCT b.project_id FROM asset_bindings b \
         JOIN projects p ON p.tenant_id = b.tenant_id AND p.id = b.project_id \
         WHERE b.tenant_id = $1 AND b.asset_id = $2 AND b.scope_kind = 'project' \
           AND b.revoked_at IS NULL AND p.deleted_at IS NULL \
         ORDER BY b.project_id",
    )
    .bind(tenant)
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await
    .map_err(|_| internal())?
    .into_iter()
    .flatten()
    .collect();
    let mut project_summaries = Vec::with_capacity(project_ids.len());
    let mut project_fingerprints = Vec::with_capacity(project_ids.len());
    for project_id in &project_ids {
        let (fingerprint, summary) = project_audience(tx, *project_id).await?;
        project_fingerprints.push(json!([project_id.to_string(), fingerprint]));
        project_summaries.push(summary);
    }
    let canonical = json!([
        "asset-audience-v1",
        asset_id.to_string(),
        chat_rows
            .iter()
            .map(|(chat_id, user_id, use_kind)| {
                json!([chat_id.to_string(), user_id.to_string(), use_kind])
            })
            .collect::<Vec<_>>(),
        project_fingerprints,
    ])
    .to_string();
    let fingerprint = sha256_hex(canonical.as_bytes());
    let summary = json!({
        "kind": "asset",
        "assetId": asset_id,
        "fingerprint": fingerprint,
        "chatBindings": chat_rows.len(),
        "projectBindings": project_ids.len(),
        "projects": project_summaries,
    });
    Ok((fingerprint, summary))
}
