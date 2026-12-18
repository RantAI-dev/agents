//! Settlement/finalization for staged image-generation jobs.
//!
//! The provider result is staged as a pending generated asset and normalized by the shared asset
//! service. Only a ready asset succeeds and settles credits; a permanently failed normalization
//! fails the job and releases the full hold, so an unusable image is never charged.

use agents_db::TenantTx;
use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::billing::settle_image_credits;
use super::job::{
    CompletionOutcome, ImageJob, chat_still_authorized, load_job_for_update, mark_failed_locked,
    model_is_enabled, schedule_finalization, update_chat_message,
};

/// Retry cadence while the shared asset normalization job is still finalizing.
pub const FINALIZE_RETRY_SECONDS: i64 = 2;

async fn insert_usage_event(
    tx: &mut TenantTx<'_>,
    job: &ImageJob,
    output_tokens: u64,
) -> Result<(), sqlx::Error> {
    let tenant_id = tx.tenant_id().as_uuid();
    sqlx::query(
        "INSERT INTO usage_events \
           (id, tenant_id, user_id, run_id, provider_family, catalog_model, \
            input_tokens, cache_read_tokens, output_tokens, reasoning_tokens, \
            agent_id, purpose, cost_micro_usd, occurred_at) \
         VALUES ($1, $2, $3, NULL, $4, $5, 0, 0, $6, 0, NULL, 'image_generation', 0, now())",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id)
    .bind(job.actor_user_id)
    .bind(job.provider_family())
    .bind(&job.model_key)
    .bind(i64::try_from(output_tokens).unwrap_or(i64::MAX))
    .execute(tx.conn())
    .await?;
    Ok(())
}

fn asset_failure_message(code: &str) -> &'static str {
    match code {
        "unsupported_media_type" => "The image provider returned an unsupported image type.",
        "payload_too_large" => "The generated image was larger than the limit.",
        "malformed_media" | "decode_failed" | "encode_failed" => {
            "The generated image could not be verified."
        }
        "animated_media" => "The generated image was animated and cannot be used.",
        _ => "The generated image could not be saved.",
    }
}

pub(super) async fn quarantine_if_terminal(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE image_generation_jobs SET provider_state = 'quarantined', updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status IN ('failed', 'cancelled')",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job_id)
    .execute(tx.conn())
    .await?;
    Ok(())
}

async fn delete_failed_asset(
    tx: &mut TenantTx<'_>,
    tenant: Uuid,
    asset_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM assets WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(asset_id)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Settles a staged job after the shared asset normalization job finishes: ready assets succeed
/// and settle credits; failed normalization fails the job and releases the full hold.
///
/// # Errors
/// Returns a database error when locking, settlement or update fails.
pub async fn finalize_claimed_job(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
    claim_token: Uuid,
) -> Result<CompletionOutcome, sqlx::Error> {
    let Some(job) = load_job_for_update(tx, job_id).await? else {
        return Ok(CompletionOutcome::Superseded);
    };
    if matches!(job.status.as_str(), "failed" | "cancelled") {
        quarantine_if_terminal(tx, job.id).await?;
        return Ok(CompletionOutcome::Superseded);
    }
    if job.status != "running"
        || job.claim_token != Some(claim_token)
        || job.provider_state != "completed"
    {
        return Ok(CompletionOutcome::Superseded);
    }
    let Some(asset_id) = job.output_asset_id else {
        mark_failed_locked(
            tx,
            &job,
            "asset_missing",
            "The generated image could not be saved.",
            false,
        )
        .await?;
        return Ok(CompletionOutcome::Failed {
            code: "asset_missing".to_owned(),
        });
    };
    let tenant_uuid = tx.tenant_id().as_uuid();
    let asset: Option<(String, Option<String>, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT status, failure_code, revoked_at FROM assets \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant_uuid)
    .bind(asset_id)
    .fetch_optional(tx.conn())
    .await?;
    let Some((asset_status, failure_code, revoked_at)) = asset else {
        mark_failed_locked(
            tx,
            &job,
            "asset_unavailable",
            "The generated image could not be saved.",
            false,
        )
        .await?;
        return Ok(CompletionOutcome::Failed {
            code: "asset_unavailable".to_owned(),
        });
    };
    if revoked_at.is_some() || asset_status == "revoked" {
        delete_failed_asset(tx, tenant_uuid, asset_id).await?;
        mark_failed_locked(
            tx,
            &job,
            "asset_unavailable",
            "The generated image is no longer available.",
            false,
        )
        .await?;
        return Ok(CompletionOutcome::Failed {
            code: "asset_unavailable".to_owned(),
        });
    }
    if asset_status == "pending" {
        schedule_finalization(tx, &job, claim_token, FINALIZE_RETRY_SECONDS).await?;
        return Ok(CompletionOutcome::Finalizing);
    }
    if asset_status == "failed" {
        let code = failure_code
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "asset_failed".to_owned());
        delete_failed_asset(tx, tenant_uuid, asset_id).await?;
        mark_failed_locked(tx, &job, &code, asset_failure_message(&code), false).await?;
        return Ok(CompletionOutcome::Failed { code });
    }
    if asset_status != "ready" {
        delete_failed_asset(tx, tenant_uuid, asset_id).await?;
        mark_failed_locked(
            tx,
            &job,
            "asset_unavailable",
            "The generated image could not be saved.",
            false,
        )
        .await?;
        return Ok(CompletionOutcome::Failed {
            code: "asset_unavailable".to_owned(),
        });
    }
    if !model_is_enabled(tx, &job.model_key).await? {
        delete_failed_asset(tx, tenant_uuid, asset_id).await?;
        mark_failed_locked(
            tx,
            &job,
            "model_disabled",
            "The selected image model is no longer available.",
            false,
        )
        .await?;
        return Ok(CompletionOutcome::Failed {
            code: "model_disabled".to_owned(),
        });
    }
    if !chat_still_authorized(tx, job.chat_id, job.actor_user_id).await? {
        delete_failed_asset(tx, tenant_uuid, asset_id).await?;
        mark_failed_locked(
            tx,
            &job,
            "chat_unavailable",
            "The conversation is no longer available.",
            false,
        )
        .await?;
        return Ok(CompletionOutcome::Failed {
            code: "chat_unavailable".to_owned(),
        });
    }
    let settings = job.settings();
    let basis = job.price_basis();
    let output_tokens = job
        .reported_usage_json
        .0
        .get("outputTokens")
        .and_then(Value::as_u64);
    let actual =
        u64::try_from(basis.settle_credits(&settings.size, output_tokens, job.max_credits))
            .unwrap_or(0);
    let charged = if job.reservation_status == "reserved" {
        let debits = job.debits();
        settle_image_credits(tx, job.reservation_id, &debits, actual).await?
    } else {
        0
    };
    let next_reservation = if job.reservation_status == "reserved" {
        "settled"
    } else {
        job.reservation_status.as_str()
    };
    let updated = sqlx::query(
        "UPDATE image_generation_jobs \
         SET status = 'succeeded', charged_credits = $4, reservation_status = $5, \
             error_code = NULL, error_message = NULL, lease_until = NULL, claim_token = NULL, \
             next_poll_at = NULL, completed_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'running' AND claim_token = $3",
    )
    .bind(tenant_uuid)
    .bind(job.id)
    .bind(claim_token)
    .bind(charged)
    .bind(next_reservation)
    .execute(tx.conn())
    .await?;
    if updated.rows_affected() != 1 {
        return Err(sqlx::Error::Protocol(
            "image generation job changed while finalizing".to_owned(),
        ));
    }
    update_chat_message(tx, job.chat_id, job.id, "Image generation succeeded.").await?;
    insert_usage_event(tx, &job, output_tokens.unwrap_or(0)).await?;
    Ok(CompletionOutcome::Succeeded {
        asset_id,
        charged_credits: charged,
    })
}
