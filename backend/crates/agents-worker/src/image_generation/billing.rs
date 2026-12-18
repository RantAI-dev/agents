//! Atomic credit holds, settlement and release for image-generation jobs.

use agents_billing::{BucketDebit, CreditBucketKind, CreditGrant};
use agents_billing::{allocate_credits, settle_reservation};
use agents_db::TenantTx;
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

#[derive(Debug)]
pub enum CreditReserveError {
    InsufficientCredits,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for CreditReserveError {
    fn from(value: sqlx::Error) -> Self {
        Self::Db(value)
    }
}

#[derive(Debug, Clone)]
pub struct ReservedCredits {
    pub reserved_credits: i64,
    pub debits: Vec<BucketDebit>,
    pub reservation_id: Option<Uuid>,
    pub status: &'static str,
}

type GrantRow = (Uuid, String, i64, Option<DateTime<Utc>>);

fn bucket_kind(value: &str) -> Option<CreditBucketKind> {
    match value {
        "included" => Some(CreditBucketKind::Included),
        "pooled" => Some(CreditBucketKind::Pooled),
        "topup" => Some(CreditBucketKind::TopUp),
        _ => None,
    }
}

fn non_negative(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

async fn load_locked_grants(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    only_ids: Option<&[Uuid]>,
) -> Result<Vec<CreditGrant>, sqlx::Error> {
    let rows: Vec<GrantRow> = if let Some(ids) = only_ids {
        sqlx::query_as(
            "SELECT id, bucket_kind, remaining_credits, expires_at FROM credit_grants \
             WHERE tenant_id = $1 AND id = ANY($2) ORDER BY id FOR UPDATE",
        )
        .bind(tenant_id)
        .bind(ids)
        .fetch_all(tx.conn())
        .await?
    } else {
        sqlx::query_as(
            "SELECT id, bucket_kind, remaining_credits, expires_at FROM credit_grants \
             WHERE tenant_id = $1 ORDER BY id FOR UPDATE",
        )
        .bind(tenant_id)
        .fetch_all(tx.conn())
        .await?
    };
    Ok(rows
        .into_iter()
        .filter_map(|(id, kind, remaining, expires_at)| {
            Some(CreditGrant {
                id,
                kind: bucket_kind(&kind)?,
                remaining_credits: non_negative(remaining),
                expires_at,
            })
        })
        .collect())
}

async fn persist_grants(
    tx: &mut TenantTx<'_>,
    tenant_id: Uuid,
    grants: &[CreditGrant],
) -> Result<(), sqlx::Error> {
    for grant in grants {
        sqlx::query(
            "UPDATE credit_grants SET remaining_credits = $3 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_id)
        .bind(grant.id)
        .bind(i64::try_from(grant.remaining_credits).unwrap_or(i64::MAX))
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// Reserves the quoted maximum atomically with job admission. Cloud only; On-Premise keeps
/// `reservation_status = 'none'` and records usage without platform charges.
///
/// # Errors
/// Returns `InsufficientCredits` without mutating grants when the hold cannot be covered.
pub async fn reserve_image_credits(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
    needed: i64,
    cloud: bool,
) -> Result<ReservedCredits, CreditReserveError> {
    if !cloud || needed <= 0 {
        return Ok(ReservedCredits {
            reserved_credits: i64::from(cloud && needed > 0) * needed.max(0),
            debits: Vec::new(),
            reservation_id: None,
            status: "none",
        });
    }
    let tenant_id = tx.tenant_id().as_uuid();
    let mut grants = load_locked_grants(tx, tenant_id, None).await?;
    let now = Utc::now();
    let debits = allocate_credits(&mut grants, non_negative(needed), now)
        .map_err(|_| CreditReserveError::InsufficientCredits)?;
    persist_grants(tx, tenant_id, &grants).await?;
    let reservation_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO credit_reservations \
           (id, tenant_id, run_id, idempotency_key, reserved_credits, status, lease_until) \
         VALUES ($1, $2, $3, $4, $5, 'reserved', now() + INTERVAL '1 day')",
    )
    .bind(reservation_id)
    .bind(tenant_id)
    .bind(job_id)
    .bind(format!("image_generation:{job_id}"))
    .bind(needed)
    .execute(tx.conn())
    .await?;
    Ok(ReservedCredits {
        reserved_credits: needed,
        debits,
        reservation_id: Some(reservation_id),
        status: "reserved",
    })
}

#[must_use]
pub fn parse_debits(value: &Value) -> Vec<BucketDebit> {
    serde_json::from_value::<Vec<BucketDebit>>(value.clone()).unwrap_or_default()
}

#[must_use]
pub fn debits_to_json(debits: &[BucketDebit]) -> Value {
    serde_json::to_value(debits).unwrap_or(Value::Array(Vec::new()))
}

async fn apply_settlement(
    tx: &mut TenantTx<'_>,
    reservation_id: Uuid,
    debits: &[BucketDebit],
    actual_credits: u64,
    final_status: &str,
) -> Result<u64, sqlx::Error> {
    let tenant_id = tx.tenant_id().as_uuid();
    let ids: Vec<Uuid> = debits.iter().map(|debit| debit.grant_id).collect();
    let mut grants = load_locked_grants(tx, tenant_id, Some(&ids)).await?;
    let result = settle_reservation(&mut grants, debits, actual_credits);
    persist_grants(tx, tenant_id, &grants).await?;
    let charged = i64::try_from(result.charged_credits).unwrap_or(i64::MAX);
    sqlx::query(
        "UPDATE credit_reservations \
         SET status = $3, settled_credits = $4, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status IN ('reserved', 'dispatched')",
    )
    .bind(tenant_id)
    .bind(reservation_id)
    .bind(final_status)
    .bind(charged)
    .execute(tx.conn())
    .await?;
    Ok(result.charged_credits)
}

/// Settles one successful job, refunding unused credits in reverse debit order.
///
/// # Errors
/// Returns a database error when a grant or reservation row cannot be read or written.
pub async fn settle_image_credits(
    tx: &mut TenantTx<'_>,
    reservation_id: Option<Uuid>,
    debits: &[BucketDebit],
    actual_credits: u64,
) -> Result<i64, sqlx::Error> {
    let Some(reservation_id) = reservation_id else {
        return Ok(0);
    };
    let charged = apply_settlement(tx, reservation_id, debits, actual_credits, "settled").await?;
    Ok(i64::try_from(charged).unwrap_or(i64::MAX))
}

/// Releases the full hold on failure or cancellation.
///
/// # Errors
/// Returns a database error when a grant or reservation row cannot be read or written.
pub async fn release_image_credits(
    tx: &mut TenantTx<'_>,
    reservation_id: Option<Uuid>,
    debits: &[BucketDebit],
) -> Result<(), sqlx::Error> {
    let Some(reservation_id) = reservation_id else {
        return Ok(());
    };
    apply_settlement(tx, reservation_id, debits, 0, "released").await?;
    Ok(())
}
