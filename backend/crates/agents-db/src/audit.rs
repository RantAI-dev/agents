//! Append-only audit store. Rows are opaque UUIDs and labels only — never prompts or PII.

use agents_kernel::{UserId, format_iso_utc};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{DbError, TenantTx};

/// Outcome of an audited action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "text", rename_all = "snake_case")]
pub enum AuditOutcome {
    Allowed,
    Denied,
    Error,
}

/// Everything a caller supplies to append one audit event. `tenant_id` comes from `TenantTx`.
#[derive(Debug, Clone, PartialEq)]
pub struct AuditRecordInput {
    pub actor_user_id: Option<UserId>,
    pub action: String,
    pub resource_kind: String,
    pub resource_id: Option<Uuid>,
    pub outcome: AuditOutcome,
    pub ip_addr: Option<String>,
    pub request_id: String,
    pub metadata: serde_json::Value,
}

/// One audit event on the wire (`occurredAt` is RFC 3339 UTC with 3 decimals).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditEventRow {
    pub id: Uuid,
    pub actor_user_id: Option<UserId>,
    pub action: String,
    pub resource_kind: String,
    pub resource_id: Option<Uuid>,
    pub outcome: AuditOutcome,
    pub ip_addr: Option<String>,
    pub request_id: String,
    pub metadata: serde_json::Value,
    pub occurred_at: String,
}

/// Keyset page over `audit_events`; the cursor is the last `(occurredAt, id)` pair.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditPage {
    pub data: Vec<AuditEventRow>,
    pub next_cursor: Option<(DateTime<Utc>, Uuid)>,
}

#[derive(sqlx::FromRow)]
struct AuditRow {
    id: Uuid,
    actor_user_id: Option<Uuid>,
    action: String,
    resource_kind: String,
    resource_id: Option<Uuid>,
    outcome: AuditOutcome,
    ip_addr: Option<String>,
    request_id: String,
    metadata: Json<serde_json::Value>,
    occurred_at: DateTime<Utc>,
}

/// Writes and keyset-reads the immutable `audit_events` table.
pub struct AuditStore;

impl AuditStore {
    /// Appends one event inside the caller's tenant transaction.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL, trigger, or RLS failure.
    pub async fn record(tx: &mut TenantTx<'_>, input: &AuditRecordInput) -> Result<Uuid, DbError> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO audit_events \
               (id, tenant_id, actor_user_id, action, resource_kind, resource_id, \
                outcome, ip_addr, request_id, metadata) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(id)
        .bind(tx.tenant_id().as_uuid())
        .bind(input.actor_user_id.map(UserId::as_uuid))
        .bind(&input.action)
        .bind(&input.resource_kind)
        .bind(input.resource_id)
        .bind(input.outcome)
        .bind(&input.ip_addr)
        .bind(&input.request_id)
        .bind(Json(&input.metadata))
        .execute(tx.conn())
        .await?;
        Ok(id)
    }

    /// Returns up to `limit` newest events strictly older than `cursor`.
    ///
    /// # Errors
    /// Returns `DbError::Sqlx` on SQL or RLS failure.
    pub async fn list_page(
        tx: &mut TenantTx<'_>,
        limit: i64,
        cursor: Option<(DateTime<Utc>, Uuid)>,
    ) -> Result<AuditPage, DbError> {
        let (cursor_at, cursor_id) = match cursor {
            Some((at, id)) => (Some(at), Some(id)),
            None => (None, None),
        };
        let rows: Vec<AuditRow> = sqlx::query_as(
            "SELECT id, actor_user_id, action, resource_kind, resource_id, \
                    outcome, ip_addr, request_id, metadata, occurred_at \
             FROM audit_events \
             WHERE ($1::timestamptz IS NULL OR (occurred_at, id) < ($1::timestamptz, $2::uuid)) \
             ORDER BY occurred_at DESC, id DESC \
             LIMIT $3",
        )
        .bind(cursor_at)
        .bind(cursor_id)
        .bind(limit)
        .fetch_all(tx.conn())
        .await?;

        let page_size = usize::try_from(limit).unwrap_or_default();
        let next_cursor = if page_size > 0 && rows.len() == page_size {
            rows.last().map(|row| (row.occurred_at, row.id))
        } else {
            None
        };
        let data = rows
            .into_iter()
            .map(|row| AuditEventRow {
                id: row.id,
                actor_user_id: row.actor_user_id.map(UserId::from_uuid),
                action: row.action,
                resource_kind: row.resource_kind,
                resource_id: row.resource_id,
                outcome: row.outcome,
                ip_addr: row.ip_addr,
                request_id: row.request_id,
                metadata: row.metadata.0,
                occurred_at: format_iso_utc(row.occurred_at),
            })
            .collect();

        Ok(AuditPage { data, next_cursor })
    }
}
