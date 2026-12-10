//! The retained copy of a retracted answer (`docs/design/decision-engine.md` §4.3 step 4).
//!
//! One row per withdrawn assistant message, written in the same [`TenantTx`] as its tombstone. The
//! row holds a keyed digest always, and the sealed text only when the tenant chose `encrypted`.
//! Sealing and hashing are the composition root's job (`agents-crypto` and the server secret are not
//! a database concern); this module only persists what it is given and enforces the read window.
//!
//! The row-level policy on `retracted_answers` is `tenant_id = app_tenant_id()`, so a message id from
//! another tenant is simply not found: there is no second check to forget.

use chrono::{DateTime, Utc};
use tracing::instrument;
use uuid::Uuid;

use crate::TenantTx;

/// How much of a retracted answer is kept.
///
/// A subset of `agents_core::ai_policy::RetractedRetention`: `none` writes no row at all, so it has
/// no stored representation here. The database `CHECK` accepts only these two labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum RetainedContent {
    Hash,
    Encrypted,
}

impl RetainedContent {
    /// The value stored in `retracted_answers.retention` and served back to the audit reader.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hash => "hash",
            Self::Encrypted => "encrypted",
        }
    }
}

/// One row to write, with the crypto already applied.
#[derive(Debug, Clone, Copy)]
pub struct RetractedAnswerInsert<'a> {
    pub message_id: Uuid,
    pub reason_code: &'a str,
    pub retention: RetainedContent,
    /// Full HMAC-SHA256 output (32 bytes) under the tenant's derived key.
    pub content_hmac: &'a [u8],
    /// The sealed text; present exactly when `retention` is [`RetainedContent::Encrypted`].
    pub sealed_content: Option<&'a serde_json::Value>,
}

/// One stored row. `sealed_content` is still sealed: only the audit read opens it.
#[derive(Debug, Clone, PartialEq)]
pub struct RetractedAnswer {
    pub message_id: Uuid,
    pub reason_code: String,
    pub retention: RetainedContent,
    pub sealed_content: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

pub struct RetractedAnswerStore;

impl RetractedAnswerStore {
    /// Writes the retained copy of one retracted answer.
    ///
    /// # Errors
    /// Returns the driver error when the write violates a constraint, the message does not exist in
    /// this tenant, or RLS refuses the row.
    #[instrument(skip_all)]
    pub async fn insert(
        tx: &mut TenantTx<'_>,
        row: &RetractedAnswerInsert<'_>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO retracted_answers \
               (message_id, tenant_id, reason_code, retention, content_hmac, sealed_content) \
             VALUES ($1, $2, $3, $4, $5, $6) \
             ON CONFLICT (message_id) DO NOTHING",
        )
        .bind(row.message_id)
        .bind(tx.tenant_id().as_uuid())
        .bind(row.reason_code)
        .bind(row.retention)
        .bind(row.content_hmac)
        .bind(row.sealed_content)
        .execute(tx.conn())
        .await?;
        Ok(())
    }

    /// Reads one retained answer that has not expired. Expired rows are not found, whether or not
    /// the sweeper has already deleted them.
    ///
    /// # Errors
    /// Returns the driver error on a database or RLS failure.
    #[instrument(skip_all)]
    pub async fn get(
        tx: &mut TenantTx<'_>,
        message_id: Uuid,
    ) -> Result<Option<RetractedAnswer>, sqlx::Error> {
        type Row = (
            Uuid,
            String,
            RetainedContent,
            Option<serde_json::Value>,
            DateTime<Utc>,
            DateTime<Utc>,
        );
        let row: Option<Row> = sqlx::query_as(
            "SELECT message_id, reason_code, retention, sealed_content, created_at, expires_at \
             FROM retracted_answers \
             WHERE message_id = $1 AND expires_at > now()",
        )
        .bind(message_id)
        .fetch_optional(tx.conn())
        .await?;
        Ok(row.map(
            |(message_id, reason_code, retention, sealed_content, created_at, expires_at)| {
                RetractedAnswer {
                    message_id,
                    reason_code,
                    retention,
                    sealed_content,
                    created_at,
                    expires_at,
                }
            },
        ))
    }

    /// Deletes every row past its 30-day window in the caller's tenant.
    ///
    /// # Errors
    /// Returns the driver error on a database or RLS failure.
    #[instrument(skip_all)]
    pub async fn purge_expired(tx: &mut TenantTx<'_>) -> Result<u64, sqlx::Error> {
        let purged = sqlx::query("DELETE FROM retracted_answers WHERE expires_at < now()")
            .execute(tx.conn())
            .await?
            .rows_affected();
        Ok(purged)
    }
}
