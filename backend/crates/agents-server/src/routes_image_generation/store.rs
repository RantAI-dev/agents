//! Durable proposal, quote and chat tool-entry storage helpers.

use agents_db::TenantTx;
use agents_kernel::{ApiError, UserId, format_iso_utc};
use agents_runtime::image_generation::{
    ImageGenerationRequestSpec, ImageQuote, ImageQuoteCalculation, ImageSettings, QUOTE_TTL_SECONDS,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use uuid::Uuid;

use crate::routes_workspace::common::internal;

#[must_use]
pub fn fingerprint(value: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hasher.finalize().to_vec()
}

#[derive(Debug, Clone)]
pub struct ProposalRow {
    pub id: Uuid,
    pub actor_user_id: Uuid,
    pub chat_id: Uuid,
    pub state: String,
    pub purpose: String,
    pub prompt: String,
    pub aspect_ratio: String,
    pub placement: Option<String>,
    pub reference_handles: Vec<String>,
    pub model_key: String,
    pub settings: ImageSettings,
    pub expires_at: DateTime<Utc>,
    pub approved_by_job_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct QuoteRow {
    pub id: Uuid,
    pub proposal_id: Uuid,
    pub revision: i32,
    pub model_key: String,
    pub aspect_ratio: String,
    pub settings: ImageSettings,
    pub canonical_request: Value,
    pub canonical_fingerprint: Vec<u8>,
    pub rate_id: Uuid,
    pub rate_revision: i64,
    pub price_basis: String,
    pub quoted_max_credits: i64,
    pub expires_at: DateTime<Utc>,
    pub superseded_at: Option<DateTime<Utc>>,
    pub consumed_by_job_id: Option<Uuid>,
}

pub async fn create_proposal_with_quote(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    chat_id: Uuid,
    spec: &ImageGenerationRequestSpec,
    calculation: &ImageQuoteCalculation,
) -> Result<(Uuid, Uuid, DateTime<Utc>), ApiError> {
    let now = Utc::now();
    let expires_at = now + Duration::seconds(QUOTE_TTL_SECONDS);
    let proposal_id = Uuid::now_v7();
    let quote_id = Uuid::now_v7();
    let handles = serde_json::to_value(&spec.reference_handles).map_err(|_| internal())?;
    let settings = serde_json::to_value(&spec.settings).map_err(|_| internal())?;
    let canonical = &calculation.canonical_request;
    let digest = fingerprint(canonical);
    sqlx::query(
        "INSERT INTO image_generation_proposals \
           (id, tenant_id, actor_user_id, chat_id, state, purpose, prompt, aspect_ratio, placement, \
            reference_handles_json, model_key, settings_json, request_fingerprint, expires_at) \
         VALUES ($1, $2, $3, $4, 'proposed', $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(proposal_id)
    .bind(tx.tenant_id().as_uuid())
    .bind(actor.as_uuid())
    .bind(chat_id)
    .bind(&spec.purpose)
    .bind(&spec.prompt)
    .bind(&spec.aspect_ratio)
    .bind(&spec.placement)
    .bind(Json(handles))
    .bind(&spec.model_key)
    .bind(Json(settings))
    .bind(&digest)
    .bind(expires_at)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    insert_quote(
        tx,
        quote_id,
        proposal_id,
        1,
        &spec.model_key,
        &spec.aspect_ratio,
        &spec.settings,
        canonical,
        &digest,
        &calculation.quote,
        expires_at,
    )
    .await?;
    Ok((proposal_id, quote_id, expires_at))
}

#[allow(
    clippy::too_many_arguments,
    reason = "one row of immutable quote fields"
)]
async fn insert_quote(
    tx: &mut TenantTx<'_>,
    quote_id: Uuid,
    proposal_id: Uuid,
    revision: i32,
    model_key: &str,
    aspect_ratio: &str,
    settings: &ImageSettings,
    canonical_request: &Value,
    digest: &[u8],
    quote: &ImageQuote,
    expires_at: DateTime<Utc>,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO image_generation_quotes \
           (id, tenant_id, proposal_id, revision, model_key, aspect_ratio, settings_json, \
            canonical_request_json, canonical_fingerprint, rate_id, rate_revision, price_basis, \
            quoted_max_credits, expires_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(quote_id)
    .bind(tx.tenant_id().as_uuid())
    .bind(proposal_id)
    .bind(revision)
    .bind(model_key)
    .bind(aspect_ratio)
    .bind(Json(
        serde_json::to_value(settings).map_err(|_| internal())?,
    ))
    .bind(Json(canonical_request.clone()))
    .bind(digest)
    .bind(quote.rate_id)
    .bind(quote.rate_revision)
    .bind(&quote.price_basis)
    .bind(quote.max_credits)
    .bind(expires_at)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}

/// Creates a new quote after the approval changes the quoted model or settings. Previous unused
/// quotes are superseded so a stale quoteId can never be spent.
///
/// # Errors
/// Returns an internal error when the insert fails.
#[allow(
    clippy::too_many_arguments,
    reason = "approval quote identity and inputs"
)]
pub async fn replace_quote(
    tx: &mut TenantTx<'_>,
    proposal_id: Uuid,
    previous: &QuoteRow,
    spec: &ImageGenerationRequestSpec,
    calculation: &ImageQuoteCalculation,
    expires_at: DateTime<Utc>,
) -> Result<Uuid, ApiError> {
    sqlx::query(
        "UPDATE image_generation_quotes SET superseded_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND proposal_id = $2 AND consumed_by_job_id IS NULL \
           AND superseded_at IS NULL",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(proposal_id)
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    let canonical = &calculation.canonical_request;
    let digest = fingerprint(canonical);
    let quote_id = Uuid::now_v7();
    let revision = previous.revision.saturating_add(1);
    insert_quote(
        tx,
        quote_id,
        proposal_id,
        revision,
        &spec.model_key,
        &spec.aspect_ratio,
        &spec.settings,
        canonical,
        &digest,
        &calculation.quote,
        expires_at,
    )
    .await?;
    Ok(quote_id)
}

/// # Errors
/// Returns an internal error when the query fails.
#[allow(clippy::type_complexity, reason = "sql row tuple")]
pub async fn load_proposal_for_update(
    tx: &mut TenantTx<'_>,
    proposal_id: Uuid,
) -> Result<Option<ProposalRow>, ApiError> {
    let row: Option<(
        Uuid,
        Uuid,
        Uuid,
        String,
        String,
        String,
        String,
        Option<String>,
        Json<Value>,
        String,
        Json<Value>,
        DateTime<Utc>,
        Option<Uuid>,
    )> = sqlx::query_as(
        "SELECT id, actor_user_id, chat_id, state, purpose, prompt, aspect_ratio, placement, \
                reference_handles_json, model_key, settings_json, expires_at, approved_by_job_id \
         FROM image_generation_proposals \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(proposal_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.and_then(
        |(
            id,
            actor_user_id,
            chat_id,
            state,
            purpose,
            prompt,
            aspect_ratio,
            placement,
            handles,
            model_key,
            settings,
            expires_at,
            approved_by_job_id,
        )| {
            Some(ProposalRow {
                id,
                actor_user_id,
                chat_id,
                state,
                purpose,
                prompt,
                aspect_ratio,
                placement,
                reference_handles: serde_json::from_value(handles.0).ok()?,
                model_key,
                settings: serde_json::from_value(settings.0).ok()?,
                expires_at,
                approved_by_job_id,
            })
        },
    ))
}

/// # Errors
/// Returns an internal error when the query fails.
#[allow(clippy::type_complexity, reason = "sql row tuple")]
pub async fn load_quote_for_update(
    tx: &mut TenantTx<'_>,
    quote_id: Uuid,
) -> Result<Option<QuoteRow>, ApiError> {
    let row: Option<(
        Uuid,
        Uuid,
        i32,
        String,
        String,
        Json<Value>,
        Json<Value>,
        Vec<u8>,
        Uuid,
        i64,
        String,
        i64,
        DateTime<Utc>,
        Option<DateTime<Utc>>,
        Option<Uuid>,
    )> = sqlx::query_as(
        "SELECT id, proposal_id, revision, model_key, aspect_ratio, settings_json, \
                canonical_request_json, canonical_fingerprint, rate_id, rate_revision, \
                price_basis, quoted_max_credits, expires_at, superseded_at, consumed_by_job_id \
         FROM image_generation_quotes \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(quote_id)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.and_then(
        |(
            id,
            proposal_id,
            revision,
            model_key,
            aspect_ratio,
            settings,
            canonical_request,
            canonical_fingerprint,
            rate_id,
            rate_revision,
            price_basis,
            quoted_max_credits,
            expires_at,
            superseded_at,
            consumed_by_job_id,
        )| {
            Some(QuoteRow {
                id,
                proposal_id,
                revision,
                model_key,
                aspect_ratio,
                settings: serde_json::from_value(settings.0).ok()?,
                canonical_request: canonical_request.0,
                canonical_fingerprint,
                rate_id,
                rate_revision,
                price_basis,
                quoted_max_credits,
                expires_at,
                superseded_at,
                consumed_by_job_id,
            })
        },
    ))
}

/// Inserts the durable chat tool entry for a job in the approval transaction.
///
/// # Errors
/// Returns an internal error when the chat message insert fails.
pub async fn insert_job_tool_message(
    tx: &mut TenantTx<'_>,
    chat_id: Uuid,
    job_id: Uuid,
    text: &str,
) -> Result<(), ApiError> {
    let seq: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM chat_messages \
         WHERE tenant_id = $1 AND session_id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(chat_id)
    .fetch_one(tx.conn())
    .await
    .map_err(|_| internal())?;
    sqlx::query(
        "INSERT INTO chat_messages \
           (id, tenant_id, session_id, seq, role, content, exclude_from_memory) \
         VALUES ($1, $2, $3, $4, 'tool', $5, true)",
    )
    .bind(job_id)
    .bind(tx.tenant_id().as_uuid())
    .bind(chat_id)
    .bind(seq)
    .bind(Json(text.to_owned()))
    .execute(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct JobSnapshotRow {
    pub id: Uuid,
    pub status: String,
    pub output_asset_id: Option<Uuid>,
    pub reserved_credits: i64,
    pub charged_credits: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
}

impl JobSnapshotRow {
    #[must_use]
    pub fn into_dto(self) -> super::dto::ImageGenerationDto {
        let active = matches!(self.status.as_str(), "queued" | "running");
        super::dto::ImageGenerationDto {
            id: self.id,
            status: self.status,
            retry_after_ms: active.then_some(1_000),
            asset_id: self.output_asset_id,
            reserved_credits: self.reserved_credits,
            charged_credits: self.charged_credits,
            error: self.error_code.map(|code| super::dto::ImageJobErrorDto {
                code,
                message: self
                    .error_message
                    .unwrap_or_else(|| "The image could not be generated.".to_owned()),
            }),
        }
    }
}

/// # Errors
/// Returns an internal error when the query fails.
#[allow(clippy::type_complexity, reason = "sql row tuple")]
pub async fn load_job_snapshot(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
    actor: Option<Uuid>,
) -> Result<Option<JobSnapshotRow>, ApiError> {
    let row: Option<(
        Uuid,
        String,
        Option<Uuid>,
        i64,
        Option<i64>,
        Option<String>,
        Option<String>,
        DateTime<Utc>,
    )> = sqlx::query_as(
        "SELECT id, status, output_asset_id, reserved_credits, charged_credits, \
                error_code, error_message, created_at \
         FROM image_generation_jobs \
         WHERE tenant_id = $1 AND id = $2 AND ($3::uuid IS NULL OR actor_user_id = $3)",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job_id)
    .bind(actor)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?;
    Ok(row.map(
        |(
            id,
            status,
            output_asset_id,
            reserved_credits,
            charged_credits,
            error_code,
            error_message,
            created_at,
        )| JobSnapshotRow {
            id,
            status,
            output_asset_id,
            reserved_credits,
            charged_credits,
            error_code,
            error_message,
            created_at,
        },
    ))
}

#[must_use]
pub fn expires_at_iso(value: DateTime<Utc>) -> String {
    format_iso_utc(value)
}
