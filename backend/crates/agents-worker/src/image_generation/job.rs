//! Durable image-generation job rows, worker claims, terminal transitions and settlement.

use std::collections::BTreeMap;

use agents_billing::BucketDebit;
use agents_db::TenantTx;
use agents_kernel::{TenantId, UserId};
use agents_runtime::image_generation::{
    ImagePriceBasis, ImageProviderImage, ImageSettings, RECONCILE_DEADLINE_SECONDS,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::types::Json;
use uuid::Uuid;

use super::asset::{NewGeneratedAsset, register_generated_asset};
use super::billing::{debits_to_json, parse_debits, release_image_credits};
use super::finalize::quarantine_if_terminal;
use agents_storage::sha256_hex;

pub const JOB_LEASE_SECONDS: i64 = 180;

pub const JOB_COLUMNS: &str = "tenant_id, id, actor_user_id, chat_id, proposal_id, quote_id, apply_on_success, \
    status, model_key, aspect_ratio, settings_json, prompt, purpose, placement, \
    reference_handles_json, reference_digests_json, provider_adapter, provider_model, \
    max_credits, reserved_credits, charged_credits, reservation_debits_json, reservation_status, \
    reservation_id, rate_revision, price_basis, per_image_credits_json, \
    per_output_token_micro_credits, worst_case_output_tokens, reported_usage_json, \
    provider_task_id, provider_state, dispatch_started_at, reconcile_deadline, lease_until, \
    claim_token, attempts, claimed_at, next_poll_at, output_asset_id, error_code, error_message";

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ImageJob {
    pub tenant_id: Uuid,
    pub id: Uuid,
    pub actor_user_id: Uuid,
    pub chat_id: Uuid,
    pub proposal_id: Uuid,
    pub quote_id: Uuid,
    pub apply_on_success: bool,
    pub status: String,
    pub model_key: String,
    pub aspect_ratio: String,
    pub settings_json: Json<Value>,
    pub prompt: String,
    pub purpose: String,
    pub placement: Option<String>,
    pub reference_handles_json: Json<Value>,
    pub reference_digests_json: Json<Value>,
    pub provider_adapter: String,
    pub provider_model: String,
    pub max_credits: i64,
    pub reserved_credits: i64,
    pub charged_credits: Option<i64>,
    pub reservation_debits_json: Json<Value>,
    pub reservation_status: String,
    pub reservation_id: Option<Uuid>,
    pub rate_revision: i64,
    pub price_basis: String,
    pub per_image_credits_json: Option<Json<Value>>,
    pub per_output_token_micro_credits: Option<i64>,
    pub worst_case_output_tokens: Option<i64>,
    pub reported_usage_json: Json<Value>,
    pub provider_task_id: Option<String>,
    pub provider_state: String,
    pub dispatch_started_at: Option<DateTime<Utc>>,
    pub reconcile_deadline: Option<DateTime<Utc>>,
    pub lease_until: Option<DateTime<Utc>>,
    pub claim_token: Option<Uuid>,
    pub attempts: i32,
    pub claimed_at: Option<DateTime<Utc>>,
    pub next_poll_at: Option<DateTime<Utc>>,
    pub output_asset_id: Option<Uuid>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

impl ImageJob {
    #[must_use]
    pub fn debits(&self) -> Vec<BucketDebit> {
        parse_debits(&self.reservation_debits_json.0)
    }

    #[must_use]
    pub fn settings(&self) -> ImageSettings {
        serde_json::from_value(self.settings_json.0.clone()).unwrap_or(ImageSettings {
            size: "1K".to_owned(),
            background: "opaque".to_owned(),
            seed: None,
            negative_prompt: None,
        })
    }

    #[must_use]
    pub fn price_basis(&self) -> ImagePriceBasis {
        let per_image_credits = self.per_image_credits_json.as_ref().and_then(|value| {
            serde_json::from_value::<BTreeMap<String, i64>>(value.0.clone()).ok()
        });
        ImagePriceBasis {
            per_image_credits,
            per_output_token_micro_credits: self.per_output_token_micro_credits,
            worst_case_output_tokens: self
                .worst_case_output_tokens
                .and_then(|value| u64::try_from(value).ok()),
        }
    }

    #[must_use]
    pub fn adapter_kind(&self) -> Option<agents_runtime::image_generation::ImageAdapterKind> {
        agents_runtime::image_generation::ImageAdapterKind::parse(&self.provider_adapter)
    }

    #[must_use]
    pub fn provider_family(&self) -> &'static str {
        if self.provider_adapter.starts_with("tokenhub") {
            "tokenhub"
        } else {
            "openrouter"
        }
    }
}

#[derive(Debug, Clone)]
pub enum ClaimAction {
    Fresh,
    Poll { task_id: String },
    Finalize,
    FailAmbiguous,
    Scheduled,
}

#[derive(Debug, Clone)]
pub struct ClaimedJob {
    pub job: ImageJob,
    pub claim_token: Uuid,
    pub action: ClaimAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobSnapshot {
    pub id: Uuid,
    pub proposal_id: Uuid,
    pub status: String,
    pub provider_state: String,
    pub asset_id: Option<Uuid>,
    pub reserved_credits: i64,
    pub charged_credits: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

impl From<&ImageJob> for JobSnapshot {
    fn from(job: &ImageJob) -> Self {
        Self {
            id: job.id,
            proposal_id: job.proposal_id,
            status: job.status.clone(),
            provider_state: job.provider_state.clone(),
            asset_id: job.output_asset_id,
            reserved_credits: job.reserved_credits,
            charged_credits: job.charged_credits,
            error_code: job.error_code.clone(),
            error_message: job.error_message.clone(),
        }
    }
}

pub(super) async fn load_job_for_update(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
) -> Result<Option<ImageJob>, sqlx::Error> {
    let sql = format!(
        "SELECT {JOB_COLUMNS} FROM image_generation_jobs \
         WHERE tenant_id = $1 AND id = $2 FOR UPDATE"
    );
    sqlx::query_as::<_, ImageJob>(&sql)
        .bind(tx.tenant_id().as_uuid())
        .bind(job_id)
        .fetch_optional(tx.conn())
        .await
}

/// Locks and claims one due job for `tenant`.
///
/// # Errors
/// Returns a database error when the claim query or fence update fails.
pub async fn claim_next_job(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
) -> Result<Option<ClaimedJob>, sqlx::Error> {
    let sql = format!(
        "SELECT {JOB_COLUMNS} FROM image_generation_jobs \
         WHERE tenant_id = $1 AND ( \
           (status = 'queued' AND (next_poll_at IS NULL OR next_poll_at <= now())) \
           OR (status = 'running' AND provider_state = 'ambiguous' \
               AND reconcile_deadline IS NOT NULL AND reconcile_deadline <= now()) \
           OR (status = 'running' AND provider_state IN ('pending', 'dispatched', 'submitted') \
               AND (lease_until IS NULL OR lease_until <= now()) \
               AND (next_poll_at IS NULL OR next_poll_at <= now())) \
           OR (status = 'running' AND provider_state = 'completed' \
               AND (lease_until IS NULL OR lease_until <= now()) \
               AND (next_poll_at IS NULL OR next_poll_at <= now())) \
         ) \
         ORDER BY created_at ASC, id ASC LIMIT 1 FOR UPDATE SKIP LOCKED"
    );
    let Some(mut job) = sqlx::query_as::<_, ImageJob>(&sql)
        .bind(tenant.as_uuid())
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    let now = Utc::now();
    let claim_token = Uuid::now_v7();
    if job.status == "queued" {
        sqlx::query(
            "UPDATE image_generation_jobs \
             SET status = 'running', attempts = attempts + 1, claimed_at = now(), \
                 lease_until = now() + make_interval(secs => $3), claim_token = $4, \
                 next_poll_at = NULL, updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant.as_uuid())
        .bind(job.id)
        .bind(f64::from(i32::try_from(JOB_LEASE_SECONDS).unwrap_or(180)))
        .bind(claim_token)
        .execute(tx.conn())
        .await?;
        job.status = "running".to_owned();
        job.provider_state = "pending".to_owned();
        job.claim_token = Some(claim_token);
        return Ok(Some(ClaimedJob {
            job,
            claim_token,
            action: ClaimAction::Fresh,
        }));
    }
    match job.provider_state.as_str() {
        "submitted" => {
            let Some(task_id) = job.provider_task_id.clone() else {
                mark_ambiguous(tx, tenant, &mut job, now).await?;
                let action = if job
                    .reconcile_deadline
                    .is_some_and(|deadline| deadline <= now)
                {
                    ClaimAction::FailAmbiguous
                } else {
                    ClaimAction::Scheduled
                };
                return if matches!(action, ClaimAction::FailAmbiguous) {
                    set_claim_fence(tx, tenant, &mut job, claim_token).await?;
                    Ok(Some(ClaimedJob {
                        job,
                        claim_token,
                        action,
                    }))
                } else {
                    Ok(None)
                };
            };
            set_claim_fence(tx, tenant, &mut job, claim_token).await?;
            Ok(Some(ClaimedJob {
                job,
                claim_token,
                action: ClaimAction::Poll { task_id },
            }))
        }
        "pending" if job.dispatch_started_at.is_none() => {
            set_claim_fence(tx, tenant, &mut job, claim_token).await?;
            Ok(Some(ClaimedJob {
                job,
                claim_token,
                action: ClaimAction::Fresh,
            }))
        }
        "pending" | "dispatched" => {
            mark_ambiguous(tx, tenant, &mut job, now).await?;
            if job
                .reconcile_deadline
                .is_some_and(|deadline| deadline <= now)
            {
                set_claim_fence(tx, tenant, &mut job, claim_token).await?;
                Ok(Some(ClaimedJob {
                    job,
                    claim_token,
                    action: ClaimAction::FailAmbiguous,
                }))
            } else {
                Ok(None)
            }
        }
        "ambiguous" => {
            if job
                .reconcile_deadline
                .is_some_and(|deadline| deadline <= now)
            {
                set_claim_fence(tx, tenant, &mut job, claim_token).await?;
                Ok(Some(ClaimedJob {
                    job,
                    claim_token,
                    action: ClaimAction::FailAmbiguous,
                }))
            } else {
                Ok(None)
            }
        }
        "completed" => {
            set_claim_fence(tx, tenant, &mut job, claim_token).await?;
            Ok(Some(ClaimedJob {
                job,
                claim_token,
                action: ClaimAction::Finalize,
            }))
        }
        _ => Ok(None),
    }
}

async fn set_claim_fence(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
    job: &mut ImageJob,
    claim_token: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET attempts = attempts + 1, claimed_at = now(), claim_token = $3, \
             lease_until = now() + make_interval(secs => $4), next_poll_at = NULL, \
             updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(job.id)
    .bind(claim_token)
    .bind(f64::from(i32::try_from(JOB_LEASE_SECONDS).unwrap_or(180)))
    .execute(tx.conn())
    .await?;
    job.claim_token = Some(claim_token);
    Ok(())
}

async fn mark_ambiguous(
    tx: &mut TenantTx<'_>,
    tenant: TenantId,
    job: &mut ImageJob,
    now: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let deadline = job
        .reconcile_deadline
        .or_else(|| {
            job.dispatch_started_at
                .map(|started| started + Duration::seconds(RECONCILE_DEADLINE_SECONDS))
        })
        .unwrap_or_else(|| now + Duration::seconds(RECONCILE_DEADLINE_SECONDS));
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET provider_state = 'ambiguous', reconcile_deadline = $3, lease_until = NULL, \
             claim_token = NULL, next_poll_at = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(job.id)
    .bind(deadline)
    .execute(tx.conn())
    .await?;
    job.provider_state = "ambiguous".to_owned();
    job.reconcile_deadline = Some(deadline);
    job.lease_until = None;
    job.claim_token = None;
    Ok(())
}

/// Persists the provider dispatch marker before any outbound request.
///
/// # Errors
/// Returns a database error when the fence update fails.
pub async fn mark_dispatching(
    tx: &mut TenantTx<'_>,
    job: &ImageJob,
    claim_token: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET provider_state = 'dispatched', dispatch_started_at = COALESCE(dispatch_started_at, now()), \
             reconcile_deadline = COALESCE(reconcile_deadline, now() + make_interval(secs => $4)), \
             updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'running' AND claim_token = $3",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(claim_token)
    .bind(f64::from(
        i32::try_from(RECONCILE_DEADLINE_SECONDS).unwrap_or(900),
    ))
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Persists the provider task ID before any polling, fencing stale workers.
///
/// # Errors
/// Returns a database error when the update fails.
pub async fn persist_task_id(
    tx: &mut TenantTx<'_>,
    job: &ImageJob,
    claim_token: Uuid,
    task_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET provider_state = 'submitted', provider_task_id = $4, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'running' AND claim_token = $3",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(claim_token)
    .bind(task_id)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Schedules a later poll and releases the lease; polling resumes on the stored task ID.
///
/// # Errors
/// Returns a database error when the update fails.
pub async fn schedule_poll(
    tx: &mut TenantTx<'_>,
    job: &ImageJob,
    claim_token: Uuid,
    delay_seconds: i64,
    ambiguous: bool,
) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    let deadline = job
        .reconcile_deadline
        .or_else(|| {
            job.dispatch_started_at
                .map(|started| started + Duration::seconds(RECONCILE_DEADLINE_SECONDS))
        })
        .unwrap_or_else(|| now + Duration::seconds(RECONCILE_DEADLINE_SECONDS));
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET provider_state = CASE WHEN $5::bool THEN 'ambiguous' ELSE 'submitted' END, \
             reconcile_deadline = COALESCE(reconcile_deadline, $4), \
             lease_until = NULL, claim_token = NULL, \
             next_poll_at = now() + make_interval(secs => $3), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'running' AND claim_token = $6",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(f64::from(i32::try_from(delay_seconds.max(0)).unwrap_or(2)))
    .bind(deadline)
    .bind(ambiguous)
    .bind(claim_token)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Schedules another finalization check while the shared asset normalization job is still working.
///
/// # Errors
/// Returns a database error when the update fails.
pub async fn schedule_finalization(
    tx: &mut TenantTx<'_>,
    job: &ImageJob,
    claim_token: Uuid,
    delay_seconds: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET lease_until = NULL, claim_token = NULL, \
             next_poll_at = now() + make_interval(secs => $3), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'running' \
           AND provider_state = 'completed' AND claim_token = $4",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(f64::from(i32::try_from(delay_seconds.max(0)).unwrap_or(2)))
    .bind(claim_token)
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Marks a claimed job ambiguous before releasing the lease.
///
/// # Errors
/// Returns a database error when the update fails.
pub async fn mark_job_ambiguous(
    tx: &mut TenantTx<'_>,
    job: &ImageJob,
    claim_token: Uuid,
) -> Result<(), sqlx::Error> {
    let now = Utc::now();
    let deadline = job
        .reconcile_deadline
        .or_else(|| {
            job.dispatch_started_at
                .map(|started| started + Duration::seconds(RECONCILE_DEADLINE_SECONDS))
        })
        .unwrap_or_else(|| now + Duration::seconds(RECONCILE_DEADLINE_SECONDS));
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET provider_state = 'ambiguous', reconcile_deadline = COALESCE(reconcile_deadline, $4), \
             lease_until = NULL, claim_token = NULL, next_poll_at = NULL, updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'running' AND claim_token = $3",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(claim_token)
    .bind(deadline)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn update_chat_message(
    tx: &mut TenantTx<'_>,
    chat_id: Uuid,
    message_id: Uuid,
    text: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE chat_messages SET content = to_jsonb($3::text) \
         WHERE tenant_id = $1 AND id = $2 AND session_id = $4",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(message_id)
    .bind(text)
    .bind(chat_id)
    .execute(tx.conn())
    .await?;
    Ok(())
}

pub async fn model_is_enabled(tx: &mut TenantTx<'_>, model_key: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM image_models m \
           JOIN image_model_workspace_settings s \
             ON s.model_key = m.key AND s.tenant_id = $1 \
           WHERE m.key = $2 AND m.is_enabled AND s.is_enabled \
         )",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(model_key)
    .fetch_one(tx.conn())
    .await
}

pub(super) async fn chat_still_authorized(
    tx: &mut TenantTx<'_>,
    chat_id: Uuid,
    actor: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS( \
           SELECT 1 FROM chat_sessions \
           WHERE tenant_id = $1 AND id = $2 AND user_id = $3 \
             AND deleted_at IS NULL AND NOT is_incognito \
             AND (expires_at IS NULL OR expires_at > now()) \
         )",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(chat_id)
    .bind(actor)
    .fetch_one(tx.conn())
    .await
}

async fn release_hold(tx: &mut TenantTx<'_>, job: &ImageJob) -> Result<(), sqlx::Error> {
    if job.reservation_status == "reserved" {
        let debits = job.debits();
        release_image_credits(tx, job.reservation_id, &debits).await?;
    }
    Ok(())
}

pub(super) async fn mark_failed_locked(
    tx: &mut TenantTx<'_>,
    job: &ImageJob,
    code: &str,
    message: &str,
    cost_review: bool,
) -> Result<(), sqlx::Error> {
    release_hold(tx, job).await?;
    let next_reservation = if job.reservation_status == "reserved" {
        "released"
    } else {
        job.reservation_status.as_str()
    };
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET status = 'failed', charged_credits = 0, reservation_status = $3, \
             output_asset_id = NULL, error_code = $4, error_message = $5, \
             provider_cost_review = $6, lease_until = NULL, claim_token = NULL, \
             next_poll_at = NULL, completed_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(next_reservation)
    .bind(code)
    .bind(message)
    .bind(cost_review)
    .execute(tx.conn())
    .await?;
    update_chat_message(tx, job.chat_id, job.id, "Image generation failed.").await?;
    Ok(())
}

/// Fails a claimed job once, releasing its hold unless it is already terminal.
///
/// # Errors
/// Returns a database error when locking or updating fails.
pub async fn fail_claimed_job(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
    claim_token: Uuid,
    code: &str,
    message: &str,
    cost_review: bool,
) -> Result<String, sqlx::Error> {
    let Some(job) = load_job_for_update(tx, job_id).await? else {
        return Ok("failed".to_owned());
    };
    if job.status != "running" || job.claim_token != Some(claim_token) {
        return Ok(job.status);
    }
    mark_failed_locked(tx, &job, code, message, cost_review).await?;
    Ok("failed".to_owned())
}

/// Cancels a job for its actor. A terminal job is returned unchanged; repeating is harmless.
///
/// # Errors
/// Returns a database error when locking or updating fails.
pub async fn cancel_job(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    job_id: Uuid,
) -> Result<Option<JobSnapshot>, sqlx::Error> {
    let Some(job) = load_job_for_update(tx, job_id).await? else {
        return Ok(None);
    };
    if job.actor_user_id != actor.as_uuid() {
        return Ok(None);
    }
    if matches!(job.status.as_str(), "succeeded" | "failed" | "cancelled") {
        return Ok(Some(JobSnapshot::from(&job)));
    }
    if let Some(asset_id) = job.output_asset_id {
        // A staged generated asset must not remain visible after cancellation wins.
        sqlx::query("DELETE FROM assets WHERE tenant_id = $1 AND id = $2")
            .bind(tx.tenant_id().as_uuid())
            .bind(asset_id)
            .execute(tx.conn())
            .await?;
    }
    release_hold(tx, &job).await?;
    let next_reservation = if job.reservation_status == "reserved" {
        "released"
    } else {
        job.reservation_status.as_str()
    };
    let next_provider_state = if job.provider_state == "completed" {
        "quarantined"
    } else {
        job.provider_state.as_str()
    };
    sqlx::query(
        "UPDATE image_generation_jobs \
         SET status = 'cancelled', charged_credits = 0, reservation_status = $3, \
             provider_state = $4, output_asset_id = NULL, error_code = NULL, \
             error_message = NULL, lease_until = NULL, claim_token = NULL, \
             next_poll_at = NULL, completed_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(next_reservation)
    .bind(next_provider_state)
    .execute(tx.conn())
    .await?;
    update_chat_message(tx, job.chat_id, job.id, "Image generation cancelled.").await?;
    Ok(Some(JobSnapshot {
        id: job.id,
        proposal_id: job.proposal_id,
        status: "cancelled".to_owned(),
        provider_state: job.provider_state.clone(),
        asset_id: None,
        reserved_credits: job.reserved_credits,
        charged_credits: Some(0),
        error_code: None,
        error_message: None,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompletionOutcome {
    Succeeded {
        asset_id: Uuid,
        charged_credits: i64,
    },
    Staged {
        asset_id: Uuid,
    },
    Finalizing,
    Superseded,
    Failed {
        code: String,
    },
}

/// Stages a successful provider result once: registers the real pending asset with its chat
/// binding and shared normalization job, then keeps the job `running` in the `completed` /
/// finalizing phase. Settlement happens only after normalization produces a ready asset.
///
/// # Errors
/// Returns a database error when locking, asset registration or the state update fails.
pub async fn complete_claimed_job(
    tx: &mut TenantTx<'_>,
    job_id: Uuid,
    claim_token: Uuid,
    asset_id: Uuid,
    source_object_key: &str,
    image: &ImageProviderImage,
) -> Result<CompletionOutcome, sqlx::Error> {
    let Some(job) = load_job_for_update(tx, job_id).await? else {
        return Ok(CompletionOutcome::Superseded);
    };
    if matches!(job.status.as_str(), "failed" | "cancelled") {
        quarantine_if_terminal(tx, job.id).await?;
        return Ok(CompletionOutcome::Superseded);
    }
    if job.status != "running" || job.claim_token != Some(claim_token) {
        return Ok(CompletionOutcome::Superseded);
    }
    if !model_is_enabled(tx, &job.model_key).await? {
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
    let tenant = TenantId::from_uuid(tx.tenant_id().as_uuid());
    let actor = UserId::from_uuid(job.actor_user_id);
    let digest = sha256_hex(&image.bytes);
    let byte_size = i64::try_from(image.bytes.len()).unwrap_or(i64::MAX);
    register_generated_asset(
        tx,
        &NewGeneratedAsset {
            tenant,
            actor,
            chat_id: job.chat_id,
            job_id: job.id,
            asset_id,
            source_object_key,
            sha256: &digest,
            mime: &image.mime,
            byte_size,
            purpose: &job.purpose,
        },
    )
    .await?;
    let reported = json!({
        "images": image.usage.images,
        "outputTokens": image.usage.output_tokens,
    });
    let updated = sqlx::query(
        "UPDATE image_generation_jobs \
         SET provider_state = 'completed', output_asset_id = $4, output_mime = $5, \
             output_sha256 = $6, reported_usage_json = $7, lease_until = NULL, \
             claim_token = NULL, next_poll_at = now(), updated_at = now() \
         WHERE tenant_id = $1 AND id = $2 AND status = 'running' AND claim_token = $3",
    )
    .bind(tx.tenant_id().as_uuid())
    .bind(job.id)
    .bind(claim_token)
    .bind(asset_id)
    .bind(&image.mime)
    .bind(&digest)
    .bind(&reported)
    .execute(tx.conn())
    .await?;
    if updated.rows_affected() != 1 {
        return Err(sqlx::Error::Protocol(
            "image generation job changed while staging its result".to_owned(),
        ));
    }
    update_chat_message(tx, job.chat_id, job.id, "Image generation finalizing.").await?;
    Ok(CompletionOutcome::Staged { asset_id })
}

/// Stores the raw quoted debit plan on the job at admission.
#[must_use]
pub fn debits_json(debits: &[BucketDebit]) -> Value {
    debits_to_json(debits)
}
