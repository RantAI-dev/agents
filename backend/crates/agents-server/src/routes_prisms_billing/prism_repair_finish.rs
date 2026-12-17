//! Terminal failure recording for the one automatic Motion repair pass.

use agents_auth::sessions::Principal;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::prism_validate::PendingPrismCheck;
use super::shared::tenant_tx;
use crate::AppState;

/// Records a failed repair on the occurrence and the version it tried to fix.
pub(super) async fn finish_failed(
    state: &AppState,
    principal: &Principal,
    check: &PendingPrismCheck,
    claimed_at: DateTime<Utc>,
) {
    let tenant = principal.tenant_id.as_uuid();
    let Ok(mut tx) = tenant_tx(state, principal).await else {
        return;
    };
    let updated = sqlx::query(
        "UPDATE chat_prism_occurrences SET repair_status = 'failed' \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = $4 \
           AND repair_status = 'repairing' AND repair_claimed_at = $5",
    )
    .bind(tenant)
    .bind(check.chat_id)
    .bind(&check.message_id)
    .bind(check.ordinal)
    .bind(claimed_at)
    .execute(tx.conn())
    .await;
    if !updated.is_ok_and(|result| result.rows_affected() == 1) {
        let _ = tx.rollback().await;
        return;
    }
    let _ = sqlx::query(
        "UPDATE prism_versions SET repair_status = 'failed' \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3 \
           AND validation_status = 'invalid' \
           AND COALESCE(repair_status, '') <> 'repaired'",
    )
    .bind(tenant)
    .bind(check.prism_id)
    .bind(check.version)
    .execute(tx.conn())
    .await;
    let _ = tx.commit().await;
}

/// Test hook for exercising stale-claim `finish_failed` races deterministically.
#[doc(hidden)]
#[allow(
    clippy::too_many_arguments,
    reason = "test hook mirroring PendingPrismCheck fields"
)]
pub async fn finish_failed_for_test(
    state: &AppState,
    principal: &Principal,
    chat_id: Uuid,
    message_id: String,
    ordinal: i32,
    prism_id: Uuid,
    version: i32,
    claimed_at: DateTime<Utc>,
) {
    let check = PendingPrismCheck {
        chat_id,
        message_id,
        ordinal,
        prism_id,
        version,
    };
    finish_failed(state, principal, &check, claimed_at).await;
}
