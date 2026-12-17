//! M5-C proofs: erasure transitions, PITR deletion replay, fair concurrent dequeue, and lease
//! sweeping against a live PostgreSQL 18 instance.
//!
//! All live phases share one test so parallel nextest processes cannot steal one another's jobs.

mod file_deletion;
mod knowledge;
mod motion;
mod motion_export;
mod motion_identity;
mod motion_identity_support;
mod motion_proposals;

use std::collections::HashSet;
use std::error::Error;
use std::sync::Arc;
use std::sync::Mutex;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_worker::erasure::{
    ErasureError, ErasurePolicy, ErasureState, PostRestoreDeletionLog, advance_erasure,
    replay_deletions_after_pitr_restore, request_erasure,
};
use agents_worker::queue::{
    QueuedJob, complete_job, complete_locked_job, dequeue_next_fair, enqueue_job, fail_job,
    lock_job_for_finish, renew_job_lease,
};
use agents_worker::sweeper::reap_expired_leases;
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::json;
use sqlx::error::BoxDynError;
use uuid::Uuid;

type BoxError = Box<dyn Error + Send + Sync>;

fn test_urls() -> Result<Option<(String, String, String)>, BoxError> {
    let Ok(migrator) = std::env::var("MIGRATOR_DATABASE_URL") else {
        return no_db();
    };
    let Ok(app) = std::env::var("DATABASE_URL") else {
        return no_db();
    };
    let Ok(maint) = std::env::var("MAINTENANCE_DATABASE_URL") else {
        return no_db();
    };
    Ok(Some((migrator, app, maint)))
}

fn no_db<T>() -> Result<Option<T>, BoxError> {
    if std::env::var("CI").is_ok() {
        return Err("DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI".into());
    }
    Ok(None)
}

/// Explicit Motion pilot opt-in for integration test processes only.
fn motion_pilots_on(command: &mut tokio::process::Command) {
    command.env("MOTION_TEST_PILOTS", "1");
    for var in [
        "MOTION_AUTHORING",
        "MOTION_REVIEW",
        "MOTION_PROPOSALS",
        "MOTION_EXPORT",
    ] {
        command.env(var, "on");
    }
}

async fn enter_motion_enabled_test() -> Result<bool, BoxError> {
    if std::env::var("MOTION_TEST_PILOTS").ok().as_deref() == Some("1") {
        return Ok(true);
    }
    if test_urls()?.is_none() {
        return Ok(false);
    }
    let test_name = std::thread::current()
        .name()
        .ok_or("test thread is unnamed")?
        .to_owned();
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command.args([test_name.as_str(), "--exact", "--nocapture"]);
    motion_pilots_on(&mut command);
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(format!(
            "motion-enabled test child {test_name} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        )
        .into());
    }
    Ok(false)
}

async fn seed_tenant(
    pool: &DbPool,
    tenant_id: TenantId,
    user_id: UserId,
    suffix: &str,
) -> Result<(), BoxError> {
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, $3)")
        .bind(tenant_id.as_uuid())
        .bind(format!("m5c-{suffix}-{tenant_id}"))
        .bind(format!("M5-C {suffix}"))
        .execute(pool.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(user_id.as_uuid())
        .bind(format!("m5c-{user_id}@example.test"))
        .bind("M5-C Worker")
        .execute(pool.raw_pool())
        .await?;
    Ok(())
}

async fn reset_queue(pool: &DbPool) -> Result<(), BoxError> {
    sqlx::query(
        "UPDATE jobs SET status = 'succeeded', lease_until = NULL \
         WHERE status IN ('queued', 'running')",
    )
    .execute(pool.raw_pool())
    .await?;
    Ok(())
}

async fn job_status(pool: &DbPool, id: Uuid) -> Result<String, BoxError> {
    let status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
        .bind(id)
        .fetch_one(pool.raw_pool())
        .await?;
    Ok(status)
}

/// The F6 finish protocol from a job runner, against `chat_runs` as the run table: lock and
/// fence first, update only an active run, complete the job, then commit — or write nothing.
async fn try_finish_chat_run(
    pool: &DbPool,
    job: &QueuedJob,
    run_id: Uuid,
) -> Result<bool, BoxError> {
    let mut tx = pool
        .begin_tenant(job.tenant_id, Some(job.principal_id))
        .await?;
    if !lock_job_for_finish(&mut tx, job).await? {
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE chat_runs SET status = 'completed' WHERE id = $1 AND status = 'running'",
    )
    .bind(run_id)
    .execute(tx.conn())
    .await?
    .rows_affected();
    if updated == 0 {
        return Ok(false);
    }
    if !complete_locked_job(&mut tx, job).await? {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

async fn seed_chat_run(
    pool: &DbPool,
    tenant_id: TenantId,
    user_id: UserId,
    lease_until: DateTime<Utc>,
) -> Result<Uuid, BoxError> {
    let session_id = Uuid::now_v7();
    let run_id = Uuid::now_v7();
    let mut tx = pool.begin_tenant(tenant_id, Some(user_id)).await?;
    sqlx::query(
        "INSERT INTO chat_sessions (id, tenant_id, user_id, title) VALUES ($1, $2, $3, 'sweep')",
    )
    .bind(session_id)
    .bind(tenant_id.as_uuid())
    .bind(user_id.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO chat_runs (id, tenant_id, session_id, user_id, status, lease_until) \
         VALUES ($1, $2, $3, $4, 'running', $5)",
    )
    .bind(run_id)
    .bind(tenant_id.as_uuid())
    .bind(session_id)
    .bind(user_id.as_uuid())
    .bind(lease_until)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(run_id)
}

async fn chat_run_status(
    pool: &DbPool,
    tenant_id: TenantId,
    user_id: UserId,
    id: Uuid,
) -> Result<String, BoxError> {
    let mut tx = pool.begin_tenant(tenant_id, Some(user_id)).await?;
    let status: String = sqlx::query_scalar("SELECT status FROM chat_runs WHERE id = $1")
        .bind(id)
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(status)
}

fn policy(legal_hold: bool, requested_at: Option<DateTime<Utc>>) -> ErasurePolicy {
    ErasurePolicy {
        tenant_id: TenantId::new(),
        retention_days: 365,
        legal_hold,
        state: if requested_at.is_some() {
            ErasureState::Grace
        } else {
            ErasureState::Active
        },
        requested_at,
    }
}

fn instant(offset_secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + offset_secs, 0)
        .single()
        .unwrap_or_else(Utc::now)
}

#[test]
fn legal_hold_blocks_erasure_request() {
    let result = request_erasure(policy(true, None), instant(0));
    assert_eq!(result, Err(ErasureError::LegalHoldActive));
}

#[test]
fn erasure_stays_in_grace_before_thirty_days() -> Result<(), ErasureError> {
    let requested = request_erasure(policy(false, None), instant(0))?;
    assert_eq!(requested.state, ErasureState::Grace);

    let before = advance_erasure(requested.clone(), instant(0) + Duration::days(29))?;
    assert_eq!(before.state, ErasureState::Grace);
    assert_eq!(before.requested_at, requested.requested_at);
    Ok(())
}

#[test]
fn erasure_crosses_to_purging_then_purged_after_thirty_days() -> Result<(), ErasureError> {
    let start = instant(0);
    let requested = request_erasure(policy(false, None), start)?;
    let hold = advance_erasure(
        {
            let mut held = requested.clone();
            held.legal_hold = true;
            held
        },
        start + Duration::days(31),
    );
    assert_eq!(hold, Err(ErasureError::LegalHoldActive));

    let purging = advance_erasure(requested, start + Duration::days(30))?;
    assert_eq!(purging.state, ErasureState::Purging);
    let purged = advance_erasure(purging, start + Duration::days(31))?;
    assert_eq!(purged.state, ErasureState::Purged);
    Ok(())
}

#[test]
fn pitr_replay_catches_resurrected_tenants() {
    let a = TenantId::new();
    let b = TenantId::new();
    let c = TenantId::new();
    let mut log = PostRestoreDeletionLog::default();
    log.record(a, instant(0));
    log.record(b, instant(10));

    let replayed = replay_deletions_after_pitr_restore(&log.tombstones, &[b, c]);
    assert_eq!(replayed, vec![b]);
    assert!(replay_deletions_after_pitr_restore(&log.tombstones, &[c]).is_empty());
}

#[tokio::test]
async fn live_fair_dequeue_concurrency_and_lease_sweeper() -> Result<(), BoxError> {
    let Some((migrator_url, app_url, maint_url)) = test_urls()? else {
        return Ok(());
    };

    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 12).await?;
    let maint = DbPool::connect(&maint_url, 4).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_a = UserId::new();
    let user_b = UserId::new();
    seed_tenant(&pool, tenant_a, user_a, "a").await?;
    seed_tenant(&pool, tenant_b, user_b, "b").await?;

    // 1. Concurrent workers with SKIP LOCKED must never claim the same job twice.
    reset_queue(&pool).await?;
    let mut enqueued = Vec::new();
    for index in 0..12_i32 {
        enqueued.push(
            enqueue_job(
                &pool,
                tenant_a,
                user_a,
                "concurrency",
                json!({ "index": index }),
            )
            .await?,
        );
    }

    let claimed: Arc<Mutex<Vec<Uuid>>> = Arc::new(Mutex::new(Vec::new()));
    let mut workers = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let pool = pool.clone();
        let claimed = Arc::clone(&claimed);
        workers.spawn(async move {
            loop {
                match dequeue_next_fair(&pool, 60, &["concurrency"], None).await? {
                    Some(job) => {
                        if let Ok(mut ids) = claimed.lock() {
                            ids.push(job.id);
                        }
                    }
                    None => return Ok::<(), BoxDynError>(()),
                }
            }
        });
    }
    while let Some(result) = workers.join_next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => return Err(error),
            Err(error) => return Err(Box::new(error)),
        }
    }
    let ids = claimed
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    let unique: HashSet<Uuid> = ids.iter().copied().collect();
    assert_eq!(unique.len(), ids.len(), "a job was claimed twice");
    let expected: HashSet<Uuid> = enqueued.iter().copied().collect();
    assert!(
        expected.is_subset(&unique),
        "concurrent workers missed an enqueued job"
    );

    // 2. Fairness: tenant B (no running jobs) is served ahead of tenant A (one running job).
    reset_queue(&pool).await?;
    let a_queued = enqueue_job(&pool, tenant_a, user_a, "fair-a", json!({})).await?;
    let a_running = enqueue_job(&pool, tenant_a, user_a, "fair-a-running", json!({})).await?;
    let b_queued = enqueue_job(&pool, tenant_b, user_b, "fair-b", json!({})).await?;
    sqlx::query(
        "UPDATE jobs SET status = 'running', lease_until = now() + INTERVAL '5 minutes' \
         WHERE id = $1",
    )
    .bind(a_running)
    .execute(pool.raw_pool())
    .await?;

    let claimed =
        match dequeue_next_fair(&pool, 60, &["fair-a", "fair-a-running", "fair-b"], None).await? {
            Some(job) => job,
            None => return Err("fair dequeue found no due job".into()),
        };
    assert_eq!(claimed.tenant_id, tenant_b, "noisy tenant starved tenant B");
    assert_eq!(claimed.id, b_queued);
    assert_eq!(claimed.attempts, 1);
    assert!(complete_job(&pool, b_queued, claimed.attempts).await?);
    // a_running was flipped to running by hand, so its attempts counter is still 0.
    assert!(fail_job(&pool, a_running, 0).await?);
    assert_eq!(job_status(&pool, a_queued).await?, "queued");

    // 3. Dead leases fail cleanly; live leases are untouched.
    reset_queue(&pool).await?;
    let expired_job = enqueue_job(&pool, tenant_a, user_a, "expired", json!({})).await?;
    let live_job = enqueue_job(&pool, tenant_a, user_a, "live", json!({})).await?;
    let queued_job = enqueue_job(&pool, tenant_a, user_a, "queued", json!({})).await?;
    sqlx::query(
        "UPDATE jobs SET status = 'running', lease_until = now() - INTERVAL '1 minute' \
         WHERE id = $1",
    )
    .bind(expired_job)
    .execute(pool.raw_pool())
    .await?;
    sqlx::query(
        "UPDATE jobs SET status = 'running', lease_until = now() + INTERVAL '5 minutes' \
         WHERE id = $1",
    )
    .bind(live_job)
    .execute(pool.raw_pool())
    .await?;

    let expired_run =
        seed_chat_run(&pool, tenant_a, user_a, Utc::now() - Duration::minutes(1)).await?;
    let live_run =
        seed_chat_run(&pool, tenant_a, user_a, Utc::now() + Duration::minutes(5)).await?;

    // Seed one expired and one live Incognito session to prove M4 maintenance sweeping.
    let expired_incog = Uuid::now_v7();
    let live_incog = Uuid::now_v7();
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title, is_incognito, expires_at) \
             VALUES ($1, $2, $3, 'Expired Incog', true, $4), ($5, $2, $3, 'Live Incog', true, $6)",
        )
        .bind(expired_incog)
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .bind(Utc::now() - Duration::minutes(5))
        .bind(live_incog)
        .bind(Utc::now() + Duration::hours(12))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Retained copies of retracted answers (§4.3 step 4): one past its 30-day window, one still
    // inside it, so the sweep proves both the deletion and that it is scoped by the window.
    let (expired_retained, live_retained) = {
        let session_id = Uuid::now_v7();
        let expired_message = Uuid::now_v7();
        let live_message = Uuid::now_v7();
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title) \
             VALUES ($1, $2, $3, 'retention sweep')",
        )
        .bind(session_id)
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .execute(tx.conn())
        .await?;
        for (message_id, seq) in [(expired_message, 1_i64), (live_message, 2_i64)] {
            sqlx::query(
                "INSERT INTO chat_messages \
                 (id, tenant_id, session_id, seq, role, content, status, retraction_reason) \
                 VALUES ($1, $2, $3, $4, 'assistant', '\"\"'::jsonb, 'retracted', 'pii_output')",
            )
            .bind(message_id)
            .bind(tenant_a.as_uuid())
            .bind(session_id)
            .bind(seq)
            .execute(tx.conn())
            .await?;
        }
        sqlx::query(
            "INSERT INTO retracted_answers \
               (message_id, tenant_id, reason_code, retention, content_hmac, created_at, expires_at) \
             VALUES ($1, $2, 'pii_output', 'hash', $3, \
                     now() - INTERVAL '31 days', now() - INTERVAL '1 day'), \
                    ($4, $2, 'pii_output', 'hash', $3, now(), now() + INTERVAL '30 days')",
        )
        .bind(expired_message)
        .bind(tenant_a.as_uuid())
        .bind(vec![7_u8; 32])
        .bind(live_message)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        (expired_message, live_message)
    };

    let report = reap_expired_leases(&maint).await?;
    assert!(report.jobs_failed >= 1, "no expired job was reaped");
    assert!(
        report.chat_runs_failed >= 1,
        "no expired chat run was reaped"
    );
    assert!(
        report.incognito_sessions_purged >= 1,
        "expired incognito session must be purged by maintenance sweeper"
    );
    assert!(
        report.retracted_answers_purged >= 1,
        "a retained answer past its window must be purged by the maintenance sweeper"
    );
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        let expired_left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM chat_sessions WHERE id = $1")
                .bind(expired_incog)
                .fetch_one(tx.conn())
                .await?;
        let live_left: i64 = sqlx::query_scalar("SELECT count(*) FROM chat_sessions WHERE id = $1")
            .bind(live_incog)
            .fetch_one(tx.conn())
            .await?;
        assert_eq!(expired_left, 0, "expired incognito row must be deleted");
        assert_eq!(live_left, 1, "live incognito row must remain untouched");
        let expired_retained_left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM retracted_answers WHERE message_id = $1")
                .bind(expired_retained)
                .fetch_one(tx.conn())
                .await?;
        let live_retained_left: i64 =
            sqlx::query_scalar("SELECT count(*) FROM retracted_answers WHERE message_id = $1")
                .bind(live_retained)
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(
            expired_retained_left, 0,
            "a retained answer past its window must be deleted"
        );
        assert_eq!(
            live_retained_left, 1,
            "a retained answer inside its window must remain"
        );
        tx.commit().await?;
    }
    assert_eq!(job_status(&pool, expired_job).await?, "failed");
    assert_eq!(job_status(&pool, live_job).await?, "running");
    assert_eq!(job_status(&pool, queued_job).await?, "queued");
    assert_eq!(
        chat_run_status(&pool, tenant_a, user_a, expired_run).await?,
        "failed"
    );
    assert_eq!(
        chat_run_status(&pool, tenant_a, user_a, live_run).await?,
        "running"
    );

    // 4. Kinds filter: each consumer claims only its own kinds, in candidates and counts.
    reset_queue(&pool).await?;
    let eval_job = enqueue_job(&pool, tenant_a, user_a, "agent_eval_run", json!({})).await?;
    let other_job = enqueue_job(&pool, tenant_b, user_b, "tenant.erasure", json!({})).await?;
    assert!(
        dequeue_next_fair(&pool, 60, &["agent_eval_run"], None)
            .await?
            .is_some_and(|job| job.id == eval_job),
        "eval consumer must claim the eval job"
    );
    assert!(
        dequeue_next_fair(&pool, 60, &["agent_eval_run"], None)
            .await?
            .is_none(),
        "eval consumer claimed another kind of job"
    );
    assert!(
        dequeue_next_fair(&pool, 60, &["tenant.erasure"], None)
            .await?
            .is_some_and(|job| job.id == other_job),
        "worker consumer must claim its own kind"
    );
    assert!(
        dequeue_next_fair(&pool, 60, &["tenant.erasure"], None)
            .await?
            .is_none(),
        "worker consumer claimed an eval job"
    );

    // Tenant filter: tenant B's consumer cannot see tenant A's queued job at all.
    let a2_job = enqueue_job(&pool, tenant_a, user_a, "agent_eval_run", json!({})).await?;
    assert!(
        dequeue_next_fair(&pool, 60, &["agent_eval_run"], Some(tenant_b))
            .await?
            .is_none(),
        "tenant B claimed a job from tenant A"
    );
    assert!(
        dequeue_next_fair(&pool, 60, &["agent_eval_run"], Some(tenant_a))
            .await?
            .is_some_and(|job| job.id == a2_job),
        "tenant A could not claim its own job"
    );

    // 5. Attempts fence: a stale holder cannot complete under a newer attempt.
    assert!(
        !complete_job(&pool, eval_job, 0).await?,
        "complete with a stale attempts fence succeeded"
    );
    assert_eq!(job_status(&pool, eval_job).await?, "running");
    assert!(complete_job(&pool, eval_job, 1).await?);

    // 6. F6 finish fence: expired lease, changed attempts and a cancelled run all write nothing;
    //    a live lease finishes run and job together. Renewal refuses an already expired lease.
    reset_queue(&pool).await?;
    let claim = |kind: &'static str| {
        let pool = pool.clone();
        async move {
            enqueue_job(&pool, tenant_a, user_a, kind, json!({})).await?;
            match dequeue_next_fair(&pool, 60, &[kind], Some(tenant_a)).await? {
                Some(job) => Ok::<QueuedJob, BoxError>(job),
                None => Err("F6 job was not claimed".into()),
            }
        }
    };
    let happy_job = claim("f6-happy").await?;
    let happy_run =
        seed_chat_run(&pool, tenant_a, user_a, Utc::now() + Duration::minutes(5)).await?;
    assert!(try_finish_chat_run(&pool, &happy_job, happy_run).await?);
    assert_eq!(
        chat_run_status(&pool, tenant_a, user_a, happy_run).await?,
        "completed"
    );
    assert_eq!(job_status(&pool, happy_job.id).await?, "succeeded");

    let expired_finish_job = claim("f6-expired").await?;
    let expired_run =
        seed_chat_run(&pool, tenant_a, user_a, Utc::now() + Duration::minutes(5)).await?;
    sqlx::query("UPDATE jobs SET lease_until = now() - INTERVAL '1 minute' WHERE id = $1")
        .bind(expired_finish_job.id)
        .execute(pool.raw_pool())
        .await?;
    assert!(
        !renew_job_lease(
            &pool,
            expired_finish_job.id,
            expired_finish_job.attempts,
            60
        )
        .await?,
        "renewal extended an already expired lease"
    );
    assert!(
        !try_finish_chat_run(&pool, &expired_finish_job, expired_run).await?,
        "finish under an expired lease succeeded"
    );
    assert_eq!(
        chat_run_status(&pool, tenant_a, user_a, expired_run).await?,
        "running"
    );
    assert_eq!(job_status(&pool, expired_finish_job.id).await?, "running");

    let attempts_job = claim("f6-attempts").await?;
    let attempts_run =
        seed_chat_run(&pool, tenant_a, user_a, Utc::now() + Duration::minutes(5)).await?;
    let stale_holder = QueuedJob {
        attempts: attempts_job.attempts + 1,
        ..attempts_job.clone()
    };
    assert!(
        !try_finish_chat_run(&pool, &stale_holder, attempts_run).await?,
        "finish under a changed attempts count succeeded"
    );
    assert_eq!(
        chat_run_status(&pool, tenant_a, user_a, attempts_run).await?,
        "running"
    );
    assert_eq!(job_status(&pool, attempts_job.id).await?, "running");
    assert!(
        renew_job_lease(&pool, attempts_job.id, attempts_job.attempts, 60).await?,
        "renewal refused a live lease (control)"
    );

    let cancelled_job = claim("f6-cancelled").await?;
    let cancelled_run =
        seed_chat_run(&pool, tenant_a, user_a, Utc::now() + Duration::minutes(5)).await?;
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query("UPDATE chat_runs SET status = 'cancelled' WHERE id = $1")
            .bind(cancelled_run)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    assert!(
        !try_finish_chat_run(&pool, &cancelled_job, cancelled_run).await?,
        "finish overwrote a cancelled run"
    );
    assert_eq!(
        chat_run_status(&pool, tenant_a, user_a, cancelled_run).await?,
        "cancelled"
    );
    assert_eq!(job_status(&pool, cancelled_job.id).await?, "running");

    Ok(())
}
