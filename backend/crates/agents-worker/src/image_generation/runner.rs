//! Worker orchestration: claim, dispatch or resume poll, then settle through one terminal
//! transition. No database transaction is held across provider I/O.

use std::sync::Arc;

use agents_db::{DbPool, TenantTx};
use agents_kernel::{TenantId, UserId};
use agents_runtime::image_generation::{
    ImageAdapterRequest, ImageDispatchOutcome, ImagePollOutcome, ImageProviderImage,
    ImageProviderPort,
};
use chrono::Utc;
use uuid::Uuid;

use super::job::{
    ClaimAction, ClaimedJob, CompletionOutcome, ImageJob, cancel_job, claim_next_job,
    complete_claimed_job, fail_claimed_job, mark_dispatching, mark_job_ambiguous, model_is_enabled,
    persist_task_id, schedule_poll,
};
use crate::WorkerError;

/// Poll cadence while an asynchronous provider task is running.
pub const POLL_INTERVAL_SECONDS: i64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageJobRunOutcome {
    Pending,
    Reconciling,
    Succeeded {
        asset_id: Uuid,
        charged_credits: i64,
    },
    Failed {
        code: String,
    },
    Superseded,
    Skipped,
}

fn safe_message(code: &str) -> &'static str {
    match code {
        "model_disabled" => "The selected image model is no longer available.",
        "provider_not_configured" => "Image generation is not configured for this workspace.",
        "provider_timeout" => "The image provider took too long to respond.",
        "provider_result_too_large" => "The generated image was larger than the limit.",
        "unsupported_media_type" => "The image provider returned an unsupported image type.",
        "reconciliation_deadline_exceeded" => {
            "The image provider did not confirm the result before the reconciliation deadline."
        }
        _ => "The image could not be generated.",
    }
}

#[must_use]
pub fn adapter_request(job: &ImageJob) -> Option<ImageAdapterRequest> {
    Some(ImageAdapterRequest {
        catalog_key: job.model_key.clone(),
        provider_model: job.provider_model.clone(),
        adapter: job.adapter_kind()?,
        prompt: job.prompt.clone(),
        aspect_ratio: job.aspect_ratio.clone(),
        settings: job.settings(),
        references: Vec::new(),
    })
}

async fn fail(
    pool: &DbPool,
    job: &ImageJob,
    claim_token: Uuid,
    code: &str,
    cost_review: bool,
) -> Result<ImageJobRunOutcome, WorkerError> {
    let mut tx = pool
        .begin_tenant(
            TenantId::from_uuid(job.tenant_id),
            Some(UserId::from_uuid(job.actor_user_id)),
        )
        .await?;
    let _ = fail_claimed_job(
        &mut tx,
        job.id,
        claim_token,
        code,
        safe_message(code),
        cost_review,
    )
    .await?;
    tx.commit().await?;
    Ok(ImageJobRunOutcome::Failed {
        code: code.to_owned(),
    })
}

async fn complete(
    pool: &DbPool,
    tenant: TenantId,
    job: &ImageJob,
    claim_token: Uuid,
    image: &ImageProviderImage,
) -> Result<ImageJobRunOutcome, WorkerError> {
    let mut tx = pool
        .begin_tenant(tenant, Some(UserId::from_uuid(job.actor_user_id)))
        .await?;
    let outcome = complete_claimed_job(&mut tx, job.id, claim_token, image).await?;
    tx.commit().await?;
    Ok(match outcome {
        CompletionOutcome::Succeeded {
            asset_id,
            charged_credits,
        } => ImageJobRunOutcome::Succeeded {
            asset_id,
            charged_credits,
        },
        CompletionOutcome::Superseded => ImageJobRunOutcome::Superseded,
        CompletionOutcome::Failed { code } => ImageJobRunOutcome::Failed { code },
    })
}

async fn schedule(
    pool: &DbPool,
    tenant: TenantId,
    job: &ImageJob,
    claim_token: Uuid,
    ambiguous: bool,
) -> Result<ImageJobRunOutcome, WorkerError> {
    let mut tx = pool
        .begin_tenant(tenant, Some(UserId::from_uuid(job.actor_user_id)))
        .await?;
    schedule_poll(&mut tx, job, claim_token, POLL_INTERVAL_SECONDS, ambiguous).await?;
    tx.commit().await?;
    Ok(if ambiguous {
        ImageJobRunOutcome::Reconciling
    } else {
        ImageJobRunOutcome::Pending
    })
}

async fn run_claimed(
    pool: &DbPool,
    tenant: TenantId,
    provider: &dyn ImageProviderPort,
    claimed: ClaimedJob,
) -> Result<ImageJobRunOutcome, WorkerError> {
    let ClaimedJob {
        job,
        claim_token,
        action,
    } = claimed;
    let Some(request) = adapter_request(&job) else {
        return fail(pool, &job, claim_token, "invalid_request", false).await;
    };
    match action {
        ClaimAction::Scheduled => Ok(ImageJobRunOutcome::Skipped),
        ClaimAction::FailAmbiguous => {
            fail(
                pool,
                &job,
                claim_token,
                "reconciliation_deadline_exceeded",
                true,
            )
            .await
        }
        ClaimAction::Poll { task_id } => {
            if job
                .reconcile_deadline
                .is_some_and(|deadline| deadline <= Utc::now())
            {
                return fail(
                    pool,
                    &job,
                    claim_token,
                    "reconciliation_deadline_exceeded",
                    true,
                )
                .await;
            }
            poll_once(
                pool,
                tenant,
                provider,
                &job,
                claim_token,
                &request,
                &task_id,
            )
            .await
        }
        ClaimAction::Fresh => {
            let mut tx = pool
                .begin_tenant(tenant, Some(UserId::from_uuid(job.actor_user_id)))
                .await?;
            if !model_is_enabled(&mut tx, &job.model_key).await? {
                let _ = fail_claimed_job(
                    &mut tx,
                    job.id,
                    claim_token,
                    "model_disabled",
                    safe_message("model_disabled"),
                    false,
                )
                .await?;
                tx.commit().await?;
                return Ok(ImageJobRunOutcome::Failed {
                    code: "model_disabled".to_owned(),
                });
            }
            mark_dispatching(&mut tx, &job, claim_token).await?;
            tx.commit().await?;
            match provider.dispatch(&request).await {
                Ok(ImageDispatchOutcome::Completed(image)) => {
                    complete(pool, tenant, &job, claim_token, &image).await
                }
                Ok(ImageDispatchOutcome::Submitted { task_id }) => {
                    let mut tx = pool
                        .begin_tenant(tenant, Some(UserId::from_uuid(job.actor_user_id)))
                        .await?;
                    persist_task_id(&mut tx, &job, claim_token, &task_id).await?;
                    tx.commit().await?;
                    poll_once(
                        pool,
                        tenant,
                        provider,
                        &job,
                        claim_token,
                        &request,
                        &task_id,
                    )
                    .await
                }
                Err(error) if error.is_ambiguous() => {
                    let mut tx = pool
                        .begin_tenant(tenant, Some(UserId::from_uuid(job.actor_user_id)))
                        .await?;
                    mark_job_ambiguous(&mut tx, &job, claim_token).await?;
                    tx.commit().await?;
                    Ok(ImageJobRunOutcome::Reconciling)
                }
                Err(error) => fail(pool, &job, claim_token, error.code, false).await,
            }
        }
    }
}

async fn poll_once(
    pool: &DbPool,
    tenant: TenantId,
    provider: &dyn ImageProviderPort,
    job: &ImageJob,
    claim_token: Uuid,
    request: &ImageAdapterRequest,
    task_id: &str,
) -> Result<ImageJobRunOutcome, WorkerError> {
    match provider.poll(request, task_id).await {
        Ok(ImagePollOutcome::Completed(image)) => {
            complete(pool, tenant, job, claim_token, &image).await
        }
        Ok(ImagePollOutcome::Pending) => schedule(pool, tenant, job, claim_token, false).await,
        Ok(ImagePollOutcome::Failed { code }) => {
            let safe = if code.is_empty() {
                "provider_failed"
            } else {
                code.as_str()
            };
            fail(pool, job, claim_token, safe, false).await
        }
        Err(error) if error.is_ambiguous() => {
            if job
                .reconcile_deadline
                .is_some_and(|deadline| deadline <= Utc::now())
            {
                fail(
                    pool,
                    job,
                    claim_token,
                    "reconciliation_deadline_exceeded",
                    true,
                )
                .await
            } else {
                schedule(pool, tenant, job, claim_token, false).await
            }
        }
        Err(error) => fail(pool, job, claim_token, error.code, false).await,
    }
}

/// Claims and runs at most one due job for one tenant.
///
/// # Errors
/// Returns a worker error when the database or provider port fails unexpectedly.
pub async fn process_next_job_for_tenant(
    pool: &DbPool,
    tenant: TenantId,
    provider: &dyn ImageProviderPort,
) -> Result<Option<ImageJobRunOutcome>, WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let claimed = claim_next_job(&mut tx, tenant).await?;
    tx.commit().await?;
    let Some(claimed) = claimed else {
        return Ok(None);
    };
    let outcome = run_claimed(pool, tenant, provider, claimed).await?;
    Ok(Some(outcome))
}

/// Per-tenant bounded loop used by the worker tick and integration tests.
///
/// # Errors
/// Returns a worker error when a claim or provider step fails unexpectedly.
pub async fn drain_tenant_jobs(
    pool: &DbPool,
    tenant: TenantId,
    provider: &dyn ImageProviderPort,
    limit: usize,
) -> Result<Vec<ImageJobRunOutcome>, WorkerError> {
    let mut outcomes = Vec::new();
    for _ in 0..limit {
        let Some(outcome) = process_next_job_for_tenant(pool, tenant, provider).await? else {
            break;
        };
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

/// Tenants with at least one due image-generation job.
///
/// # Errors
/// Returns a database error when the due-tenant query fails.
pub async fn due_tenants(pool: &DbPool) -> Result<Vec<TenantId>, WorkerError> {
    let tenants: Vec<Uuid> =
        sqlx::query_scalar("SELECT t FROM image_generation_due_tenants() AS t")
            .fetch_all(pool.raw_pool())
            .await?;
    Ok(tenants.into_iter().map(TenantId::from_uuid).collect())
}

/// Processes due image-generation work across tenants, bounded per tick.
///
/// # Errors
/// Returns a database error when due tenants cannot be read.
pub async fn sweep_image_generations(
    pool: &DbPool,
    provider: Arc<dyn ImageProviderPort>,
    batch_per_tenant: usize,
) -> Result<usize, WorkerError> {
    let tenants = due_tenants(pool).await?;
    let mut processed = 0usize;
    for tenant in tenants {
        for _ in 0..batch_per_tenant {
            match process_next_job_for_tenant(pool, tenant, provider.as_ref()).await {
                Ok(Some(_)) => processed += 1,
                Ok(None) => break,
                Err(error) => {
                    tracing::warn!(tenant_id = %tenant, error = %error, "image generation job failed");
                    break;
                }
            }
        }
    }
    Ok(processed)
}

/// Cancels a job inside the caller's transaction.
///
/// # Errors
/// Returns a database error when locking or releasing credits fails.
pub async fn cancel_job_in_tx(
    tx: &mut TenantTx<'_>,
    actor: UserId,
    job_id: Uuid,
) -> Result<Option<super::job::JobSnapshot>, sqlx::Error> {
    cancel_job(tx, actor, job_id).await
}
