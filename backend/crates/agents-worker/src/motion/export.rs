//! Durable Motion MP4 export jobs: fair claims, fenced leases, cancellation, retries and output
//! verification (§7.6–§7.9, §8). The API creates jobs; this module and the worker sweep own every
//! claim, heartbeat and terminal write.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use agents_db::DbPool;
use agents_kernel::TenantId;
use agents_prism::motion_export_staging_object_key;
use std::collections::BTreeMap;

use agents_sandbox::motion_boundary::{
    MOTION_OUTPUT_QUOTA_BYTES, check_output_quota, prepare_private_dir, prepare_private_root,
    write_input_file,
};
use agents_sandbox::motion_transfer::{
    MOTION_TRANSFER_MAX_LINE, MOTION_TRANSFER_PREFIX, OutputKind, parse_manifest_line,
};
use agents_storage::ObjectStore;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use uuid::Uuid;

use super::artifacts::sha256_bytes_hex;
use super::child_transfer::{read_bounded_line, settle_transfer, stream_transfer_entries};
use super::due::export_tenants;
use super::export_claim::{AttemptControl, AttemptPoll, stage_gate, update_progress};
use super::export_cleanup as cleanup;
use super::export_commit::complete_motion_export_success;
use super::export_inputs::{InputLoad, load_export_inputs};
use super::export_verify::{JobFailure, failure_from_code, verify_output_files};
use super::render::{TempRoot, render_command, timeout_duration};
use crate::WorkerError;

/// A running export lease longer than this is abandoned and may be reclaimed by recovery.
pub const EXPORT_CLAIM_LEASE_SECS: i64 = 120;
/// Initial attempt plus two retries for transient failures.
pub const EXPORT_ATTEMPT_CAP: i32 = 3;
/// Base retry delay; the SQL retry adds random jitter up to [`EXPORT_RETRY_JITTER_SECS`].
pub const EXPORT_RETRY_BACKOFF_SECS: i64 = 60;
pub const EXPORT_RETRY_JITTER_SECS: i64 = 15;
/// Heartbeat/cancel poll cadence while the isolated child runs.
pub const EXPORT_HEARTBEAT_INTERVAL_MS: u64 = 250;
/// Supervisor cap for one encoded MP4; larger files fail verification.
pub const EXPORT_MAX_OUTPUT_BYTES: usize = 512 * 1024 * 1024;
pub(crate) const EXPORT_OUTPUT_TTL_SECS: i64 = 7 * 24 * 3600;

pub use super::export_claim::{
    ExportOutcome, ExportSweepReport, MotionExportClaim, claim_motion_export,
};

async fn classify_lost_claim(
    pool: &DbPool,
    tenant: TenantId,
    export_id: Uuid,
) -> Result<ExportOutcome, WorkerError> {
    let mut tx = pool.begin_tenant(tenant, None).await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(export_id)
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(if status.as_deref() == Some("cancelled") {
        ExportOutcome::Cancelled
    } else {
        ExportOutcome::Superseded
    })
}

async fn finish_export_failure(
    pool: &DbPool,
    claim: &MotionExportClaim,
    failure: JobFailure,
) -> Result<ExportOutcome, WorkerError> {
    let tenant_uuid = claim.tenant_id.as_uuid();
    let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
    let locked: Option<(Option<chrono::DateTime<chrono::Utc>>,)> = sqlx::query_as(
        "SELECT lease_expires_at FROM prism_motion_exports \
         WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND version = $4 \
           AND status = 'running' AND attempts = $5 AND lease_token = $6 \
           AND cancel_requested = false \
         FOR UPDATE",
    )
    .bind(tenant_uuid)
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.version)
    .bind(claim.attempts)
    .bind(claim.lease_token)
    .fetch_optional(tx.conn())
    .await?;
    let live = match locked {
        Some((Some(lease),)) => {
            sqlx::query_scalar::<_, bool>("SELECT $1::timestamptz > clock_timestamp()")
                .bind(lease)
                .fetch_one(tx.conn())
                .await?
        }
        _ => false,
    };
    let outcome = if live && failure.retryable && claim.attempts < EXPORT_ATTEMPT_CAP {
        let updated = sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'queued', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
                 heartbeat_at = NULL, cancel_requested = false, error_code = NULL, error_reason = NULL, \
                 completed_frames = 0, \
                 run_after = clock_timestamp() + make_interval(secs => $7) \
                   + make_interval(secs => random() * $8), \
                 updated_at = clock_timestamp() \
             WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND version = $4 \
               AND status = 'running' AND attempts = $5 AND lease_token = $6 \
               AND cancel_requested = false AND lease_expires_at > clock_timestamp()",
        )
        .bind(tenant_uuid)
        .bind(claim.id)
        .bind(claim.prism_id)
        .bind(claim.version)
        .bind(claim.attempts)
        .bind(claim.lease_token)
        .bind(EXPORT_RETRY_BACKOFF_SECS)
        .bind(EXPORT_RETRY_JITTER_SECS)
        .execute(tx.conn())
        .await?
        .rows_affected();
        (updated == 1).then_some(ExportOutcome::Retried)
    } else if live {
        let updated = sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'failed', stage = NULL, lease_token = NULL, lease_expires_at = NULL, \
                 error_code = $7, error_reason = $8, completed_at = clock_timestamp(), \
                 updated_at = clock_timestamp() \
             WHERE tenant_id = $1 AND id = $2 AND prism_id = $3 AND version = $4 \
               AND status = 'running' AND attempts = $5 AND lease_token = $6 \
               AND cancel_requested = false AND lease_expires_at > clock_timestamp()",
        )
        .bind(tenant_uuid)
        .bind(claim.id)
        .bind(claim.prism_id)
        .bind(claim.version)
        .bind(claim.attempts)
        .bind(claim.lease_token)
        .bind(failure.envelope)
        .bind(failure.reason)
        .execute(tx.conn())
        .await?
        .rows_affected();
        (updated == 1).then_some(ExportOutcome::Failed)
    } else {
        None
    };
    let status: Option<String> = if outcome.is_none() {
        sqlx::query_scalar(
            "SELECT status FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(tenant_uuid)
        .bind(claim.id)
        .fetch_optional(tx.conn())
        .await?
    } else {
        None
    };
    tx.commit().await?;
    let resolved = outcome.unwrap_or_else(|| {
        if status.as_deref() == Some("cancelled") {
            ExportOutcome::Cancelled
        } else {
            ExportOutcome::Superseded
        }
    });
    tracing::warn!(
        tenant_id = %tenant_uuid,
        export_id = %claim.id,
        prism_id = %claim.prism_id,
        version = claim.version,
        profile = %claim.profile,
        attempts = claim.attempts,
        code = failure.envelope,
        reason = failure.reason,
        outcome = ?resolved,
        "motion export attempt failed"
    );
    Ok(resolved)
}

async fn wait_phase(
    pool: &DbPool,
    claim: &MotionExportClaim,
    stage: &str,
    control: &AttemptControl<'_>,
) -> Result<Option<ExportOutcome>, WorkerError> {
    match stage_gate(stage, control).await? {
        AttemptPoll::Live => Ok(None),
        AttemptPoll::CancelledOrLost => Ok(Some(
            classify_lost_claim(pool, claim.tenant_id, claim.id).await?,
        )),
        AttemptPoll::TimedOut => Ok(Some(
            finish_export_failure(pool, claim, JobFailure::new("timeout", "timeout", false))
                .await?,
        )),
    }
}

enum ChildRun {
    Exited {
        success: bool,
        code: i32,
        stderr: String,
    },
    CancelledOrLost,
    TimedOut,
    QuotaExceeded,
    TransferFailed,
}

async fn run_export_child(
    control: &AttemptControl<'_>,
    in_dir: &Path,
    out_dir: &Path,
) -> Result<ChildRun, WorkerError> {
    let pool = control.pool;
    let claim = control.claim;
    let mut render = match render_command(
        in_dir,
        out_dir,
        &claim.id.to_string(),
        claim.attempts,
        &claim.engine_fingerprint,
    ) {
        Ok(command) => command,
        Err(failure) => {
            return Ok(ChildRun::Exited {
                success: false,
                code: 3,
                stderr: failure.code.to_owned(),
            });
        }
    };
    let expect_transfer = render.uses_stdout_transfer();
    render
        .command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match render.command.spawn() {
        Ok(child) => child,
        Err(_) => {
            return Ok(ChildRun::Exited {
                success: false,
                code: 3,
                stderr: "sandbox_unavailable".to_owned(),
            });
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (transfer_tx, mut transfer_rx) =
        tokio::sync::mpsc::unbounded_channel::<Result<(), &'static str>>();
    let progress_task = stdout.map(|stdout| {
        let pool = pool.clone();
        let claim = claim.clone();
        let out_path = out_dir.to_path_buf();
        let expected = BTreeMap::from([
            ("film.mp4".to_owned(), OutputKind::File),
            ("report.json".to_owned(), OutputKind::File),
        ]);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let result: Result<(), &'static str> = async {
                loop {
                    let Some(line) =
                        read_bounded_line(&mut reader, MOTION_TRANSFER_MAX_LINE).await?
                    else {
                        return if expect_transfer {
                            Err("missing_manifest")
                        } else {
                            Ok(())
                        };
                    };
                    if line.starts_with(MOTION_TRANSFER_PREFIX) {
                        let entries = parse_manifest_line(&line, &expected)?;
                        return stream_transfer_entries(&mut reader, &out_path, entries).await;
                    }
                    let mut parts = line.split_whitespace();
                    if let (Some("progress"), Some(stage), Some(done), Some(total)) =
                        (parts.next(), parts.next(), parts.next(), parts.next())
                        && parts.next().is_none()
                        && let (Ok(done), Ok(total)) = (done.parse::<i32>(), total.parse::<i32>())
                        && total == claim.total_frames
                        && (0..=total).contains(&done)
                    {
                        update_progress(&pool, &claim, stage, done).await;
                        continue;
                    }
                    if !line.trim().is_empty() {
                        return Err("verify_failed");
                    }
                }
            }
            .await;
            let _ = transfer_tx.send(result);
        })
    });
    let stderr_task = stderr.map(|stderr| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            let mut collected = String::new();
            while let Ok(Some(line)) = lines.next_line().await {
                if collected.len() < 4_096 {
                    collected.push_str(&line);
                    collected.push('\n');
                }
            }
            collected
        })
    });
    let mut interval = tokio::time::interval(Duration::from_millis(EXPORT_HEARTBEAT_INTERVAL_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut quota = tokio::time::interval(Duration::from_millis(20));
    quota.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let sleep = tokio::time::sleep_until(control.deadline);
    tokio::pin!(sleep);
    let mut loop_error: Option<WorkerError> = None;
    let mut transfer_done = false;
    let mut transfer_ok = false;
    let mut transfer_failed = false;
    let result = loop {
        tokio::select! {
            waited = child.wait() => {
                render.disarm_cleanup();
                let (success, code) = match waited {
                    Ok(status) => (status.success(), status.code().unwrap_or(-1)),
                    Err(_) => (false, -1),
                };
                break ChildRun::Exited { success, code, stderr: String::new() };
            }
            res = transfer_rx.recv(), if !transfer_done => {
                transfer_done = true;
                match res {
                    Some(Ok(())) => transfer_ok = true,
                    Some(Err("missing_manifest")) => {
                        match tokio::time::timeout(
                            Duration::from_millis(500),
                            child.wait(),
                        )
                        .await
                        {
                            Ok(Ok(status)) => {
                                render.disarm_cleanup();
                                transfer_failed = true;
                                break ChildRun::Exited {
                                    success: status.success(),
                                    code: status.code().unwrap_or(-1),
                                    stderr: String::new(),
                                };
                            }
                            _ => {
                                let _ = child.start_kill();
                                let _ = child.wait().await;
                                render.remove_container().await;
                                transfer_failed = true;
                                break ChildRun::TransferFailed;
                            }
                        }
                    }
                    Some(Err(_)) | None => {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        render.remove_container().await;
                        transfer_failed = true;
                        break ChildRun::TransferFailed;
                    }
                }
            }
            _ = quota.tick() => {
                if check_output_quota(out_dir, MOTION_OUTPUT_QUOTA_BYTES).is_err() {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    render.remove_container().await;
                    break ChildRun::QuotaExceeded;
                }
            }
            _ = interval.tick() => {
                match control.poll().await {
                    Ok(AttemptPoll::Live) => {}
                    Ok(AttemptPoll::CancelledOrLost) => {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        render.remove_container().await;
                        break ChildRun::CancelledOrLost;
                    }
                    Ok(AttemptPoll::TimedOut) => {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        render.remove_container().await;
                        break ChildRun::TimedOut;
                    }
                    Err(error) => {
                        let _ = child.start_kill();
                        let _ = child.wait().await;
                        render.remove_container().await;
                        loop_error = Some(error);
                        break ChildRun::CancelledOrLost;
                    }
                }
            }
            () = &mut sleep => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                render.remove_container().await;
                break ChildRun::TimedOut;
            }
        }
    };
    let exited_success = matches!(result, ChildRun::Exited { success: true, .. });
    let (transfer_ok, transfer_failed) = if exited_success && expect_transfer {
        settle_transfer(
            true,
            transfer_done,
            transfer_ok,
            transfer_failed,
            &mut transfer_rx,
            progress_task,
        )
        .await
    } else if let Some(task) = progress_task {
        if expect_transfer {
            task.abort();
            let _ = task.await;
        } else {
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
        (transfer_ok, transfer_failed)
    } else {
        (transfer_ok, transfer_failed)
    };
    let result = if exited_success && expect_transfer && (!transfer_ok || transfer_failed) {
        ChildRun::TransferFailed
    } else {
        result
    };
    let stderr = match stderr_task {
        Some(task) => tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default(),
        None => String::new(),
    };
    if let Some(error) = loop_error {
        return Err(error);
    }
    Ok(match result {
        ChildRun::Exited { success, code, .. } => ChildRun::Exited {
            success,
            code,
            stderr,
        },
        other => other,
    })
}

fn prepare_render_dirs(
    root: &Path,
    claim: &MotionExportClaim,
    inputs: &super::export_inputs::LoadedExport,
) -> Result<(std::path::PathBuf, std::path::PathBuf), JobFailure> {
    let in_dir = root.join("in");
    let out_dir = root.join("out");
    let stills_dir = in_dir.join("stills");
    prepare_private_dir(&in_dir).map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    prepare_private_dir(&out_dir)
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    prepare_private_dir(&stills_dir)
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    write_input_file(&in_dir.join("scene.json"), &inputs.scene_bytes)
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    for (asset_id, png) in &inputs.stills {
        write_input_file(&stills_dir.join(format!("{asset_id}.png")), png)
            .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    }
    if let Some(wav) = inputs.audio_wav.as_deref() {
        write_input_file(&in_dir.join("audio.wav"), wav)
            .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    }
    let job = json!({
        "profile": claim.profile,
        "frames": [0, claim.total_frames],
        "audio": inputs.audio_wav.is_some(),
        "outputs": ["film.mp4", "report.json"],
    });
    write_input_file(&in_dir.join("job.json"), job.to_string().as_bytes())
        .map_err(|_| JobFailure::new("internal", "encode_failed", true))?;
    Ok((in_dir, out_dir))
}

async fn record_staging_key(
    pool: &DbPool,
    claim: &MotionExportClaim,
    key: &str,
) -> Result<bool, WorkerError> {
    let mut tx = pool.begin_tenant(claim.tenant_id, None).await?;
    let updated = sqlx::query(
        "UPDATE prism_motion_export_staging \
         SET object_key = $6, state = 'uploading', updated_at = now() \
         WHERE tenant_id = $1 AND lease_token = $2 AND export_id = $3 AND prism_id = $4 \
           AND attempt = $5 AND state IN ('active', 'uploading') \
         RETURNING lease_token",
    )
    .bind(claim.tenant_id.as_uuid())
    .bind(claim.lease_token)
    .bind(claim.id)
    .bind(claim.prism_id)
    .bind(claim.attempts)
    .bind(key)
    .fetch_optional(tx.conn())
    .await?
    .is_some();
    tx.commit().await?;
    Ok(updated)
}

enum UploadOutcome {
    Done,
    Failed,
    CancelledOrLost,
    TimedOut,
}

async fn put_with_control(
    store: &ObjectStore,
    key: &str,
    bytes: &[u8],
    control: &AttemptControl<'_>,
) -> Result<UploadOutcome, WorkerError> {
    let put = store.put(key, bytes, "video/mp4");
    tokio::pin!(put);
    let mut interval = tokio::time::interval(Duration::from_millis(EXPORT_HEARTBEAT_INTERVAL_MS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let sleep = tokio::time::sleep_until(control.deadline);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            result = &mut put => {
                return Ok(if result.is_ok() { UploadOutcome::Done } else { UploadOutcome::Failed });
            }
            _ = interval.tick() => {
                match control.poll().await? {
                    AttemptPoll::Live => {}
                    AttemptPoll::CancelledOrLost => return Ok(UploadOutcome::CancelledOrLost),
                    AttemptPoll::TimedOut => return Ok(UploadOutcome::TimedOut),
                }
            }
            () = &mut sleep => return Ok(UploadOutcome::TimedOut),
        }
    }
}

/// Executes one claimed job, fenced on its lease. All temporary host files are removed on every
/// exit path, including cancellation, timeout, database errors and process death recovery.
pub async fn process_claimed_motion_export(
    pool: &DbPool,
    store: &ObjectStore,
    claim: MotionExportClaim,
) -> Result<ExportOutcome, WorkerError> {
    let root = TempRoot::new(
        std::env::temp_dir().join(format!("rantai-motion-export-{}", Uuid::now_v7().simple())),
    );
    if prepare_private_root(root.path()).is_err() {
        return finish_export_failure(
            pool,
            &claim,
            JobFailure::new("internal", "encode_failed", true),
        )
        .await;
    }
    let started = std::time::Instant::now();
    let deadline = tokio::time::Instant::now() + timeout_duration();
    let result = process_in_root(pool, store, &claim, root.path(), deadline).await;
    drop(root);
    let (outcome, peak_rss_bytes) = result?;
    if matches!(
        outcome,
        ExportOutcome::Succeeded | ExportOutcome::Failed | ExportOutcome::Cancelled
    ) {
        let render_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
        if let Err(error) = super::pilot::record_export_pilot_histograms(
            pool,
            &claim.profile,
            claim.queue_ms,
            render_ms,
            peak_rss_bytes,
            outcome,
        )
        .await
        {
            tracing::warn!(
                tenant_id = %claim.tenant_id.as_uuid(),
                export_id = %claim.id,
                error = %error,
                "motion export pilot metrics were not recorded"
            );
        }
    }
    Ok(outcome)
}

async fn process_in_root(
    pool: &DbPool,
    store: &ObjectStore,
    claim: &MotionExportClaim,
    root: &Path,
    deadline: tokio::time::Instant,
) -> Result<(ExportOutcome, Option<u64>), WorkerError> {
    let control = AttemptControl {
        pool,
        claim,
        deadline,
    };
    let loaded = match load_export_inputs(pool, store, claim, &control).await? {
        InputLoad::Loaded(loaded) => loaded,
        InputLoad::Failure(failure) => {
            return finish_export_failure(pool, claim, failure)
                .await
                .map(|o| (o, None));
        }
        InputLoad::CancelledOrLost => {
            return classify_lost_claim(pool, claim.tenant_id, claim.id)
                .await
                .map(|o| (o, None));
        }
    };
    let (in_dir, out_dir) = match prepare_render_dirs(root, claim, &loaded) {
        Ok(dirs) => dirs,
        Err(failure) => {
            return finish_export_failure(pool, claim, failure)
                .await
                .map(|o| (o, None));
        }
    };
    if let Some(outcome) = wait_phase(pool, claim, "render", &control).await? {
        return Ok((outcome, None));
    }
    let run = run_export_child(&control, &in_dir, &out_dir).await?;
    match run {
        ChildRun::CancelledOrLost => classify_lost_claim(pool, claim.tenant_id, claim.id)
            .await
            .map(|o| (o, None)),
        ChildRun::TimedOut => {
            finish_export_failure(pool, claim, JobFailure::new("timeout", "timeout", false))
                .await
                .map(|o| (o, None))
        }
        ChildRun::QuotaExceeded | ChildRun::TransferFailed => finish_export_failure(
            pool,
            claim,
            JobFailure::new("internal", "verify_failed", false),
        )
        .await
        .map(|o| (o, None)),
        ChildRun::Exited {
            success: false,
            code,
            stderr,
        } => {
            let failure = if code == 3 {
                JobFailure::new("sandbox_unavailable", "sandbox_unavailable", false)
            } else {
                let first = stderr.lines().next().unwrap_or("").trim();
                failure_from_code(if first.is_empty() { "internal" } else { first })
            };
            finish_export_failure(pool, claim, failure)
                .await
                .map(|o| (o, None))
        }
        ChildRun::Exited { success: true, .. } => {
            if let Some(outcome) = wait_phase(pool, claim, "verify", &control).await? {
                return Ok((outcome, None));
            }
            if check_output_quota(&out_dir, MOTION_OUTPUT_QUOTA_BYTES).is_err() {
                return finish_export_failure(
                    pool,
                    claim,
                    JobFailure::new("internal", "verify_failed", false),
                )
                .await
                .map(|o| (o, None));
            }
            let (film, verified) = match verify_output_files(
                &out_dir,
                claim,
                loaded.width,
                loaded.height,
                loaded.audio_wav.is_some(),
            ) {
                Ok(output) => output,
                Err(failure) => {
                    return finish_export_failure(pool, claim, failure)
                        .await
                        .map(|o| (o, None));
                }
            };
            let sha = sha256_bytes_hex(&film);
            let key = motion_export_staging_object_key(
                &claim.tenant_id.as_uuid().to_string(),
                &claim.id.to_string(),
                &claim.lease_token.to_string(),
                &sha,
            );
            let Ok(bytes) = i64::try_from(film.len()) else {
                return finish_export_failure(
                    pool,
                    claim,
                    JobFailure::new("internal", "verify_failed", false),
                )
                .await
                .map(|o| (o, None));
            };
            if !record_staging_key(pool, claim, &key).await? {
                return classify_lost_claim(pool, claim.tenant_id, claim.id)
                    .await
                    .map(|o| (o, None));
            }
            match stage_gate("upload", &control).await? {
                AttemptPoll::Live => {}
                AttemptPoll::CancelledOrLost => {
                    cleanup::discard_attempt_output(pool, store, claim, &key).await;
                    return classify_lost_claim(pool, claim.tenant_id, claim.id)
                        .await
                        .map(|o| (o, None));
                }
                AttemptPoll::TimedOut => {
                    cleanup::discard_attempt_output(pool, store, claim, &key).await;
                    return finish_export_failure(
                        pool,
                        claim,
                        JobFailure::new("timeout", "timeout", false),
                    )
                    .await
                    .map(|o| (o, None));
                }
            }
            match put_with_control(store, &key, &film, &control).await? {
                UploadOutcome::Done => {}
                UploadOutcome::Failed => {
                    cleanup::discard_attempt_output(pool, store, claim, &key).await;
                    return finish_export_failure(
                        pool,
                        claim,
                        JobFailure::new("internal", "encode_failed", true),
                    )
                    .await
                    .map(|o| (o, None));
                }
                UploadOutcome::CancelledOrLost => {
                    cleanup::discard_attempt_output(pool, store, claim, &key).await;
                    return classify_lost_claim(pool, claim.tenant_id, claim.id)
                        .await
                        .map(|o| (o, None));
                }
                UploadOutcome::TimedOut => {
                    cleanup::discard_attempt_output(pool, store, claim, &key).await;
                    return finish_export_failure(
                        pool,
                        claim,
                        JobFailure::new("timeout", "timeout", false),
                    )
                    .await
                    .map(|o| (o, None));
                }
            }
            #[cfg(debug_assertions)]
            if std::env::var("MOTION_EXPORT_TEST_EXIT_AFTER_PUT")
                .ok()
                .as_deref()
                == Some("1")
            {
                std::process::exit(17);
            }
            let completed =
                complete_motion_export_success(pool, claim, &key, &sha, bytes, &verified).await?;
            if completed {
                tracing::info!(
                    tenant_id = %claim.tenant_id.as_uuid(),
                    export_id = %claim.id,
                    prism_id = %claim.prism_id,
                    version = claim.version,
                    profile = %claim.profile,
                    attempts = claim.attempts,
                    frames = claim.total_frames,
                    output_bytes = bytes,
                    render_ms = verified.render_ms,
                    "motion export succeeded"
                );
                Ok((ExportOutcome::Succeeded, verified.peak_rss_bytes))
            } else {
                cleanup::discard_attempt_output(pool, store, claim, &key).await;
                finish_export_failure(
                    pool,
                    claim,
                    JobFailure::new("motion_invalid", "motion_invalid", false),
                )
                .await
                .map(|o| (o, None))
            }
        }
    }
}

/// Claims and processes at most one export for one tenant. `Ok(None)` means nothing is due.
pub async fn process_next_motion_export(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
) -> Result<Option<ExportOutcome>, WorkerError> {
    let Some(claim) = claim_motion_export(pool, tenant).await? else {
        return Ok(None);
    };
    Ok(Some(
        process_claimed_motion_export(pool, store, claim).await?,
    ))
}

/// One bounded tick for one tenant: retries queued work, reclaims stale leases and resumes them.
pub async fn sweep_motion_exports_tenant(
    pool: &DbPool,
    store: &ObjectStore,
    tenant: TenantId,
    batch_limit: usize,
) -> Result<ExportSweepReport, WorkerError> {
    let _ = cleanup::sweep_motion_export_cleanup_tenant(pool, tenant, batch_limit).await?;
    let mut report = ExportSweepReport::default();
    for _ in 0..batch_limit {
        match process_next_motion_export(pool, store, tenant).await? {
            Some(outcome) => report.record(outcome),
            None => break,
        }
    }
    Ok(report)
}

/// Sweeps all tenants ordered by durable service time; one tenant's failure does not stop others.
pub async fn sweep_motion_exports(
    pool: &DbPool,
    store: &ObjectStore,
    batch_limit: usize,
) -> Result<ExportSweepReport, WorkerError> {
    if batch_limit == 0 {
        return Ok(ExportSweepReport::default());
    }
    let _ = cleanup::sweep_motion_export_cleanup(pool, batch_limit).await?;
    let mut report = ExportSweepReport::default();
    let mut remaining = batch_limit;
    while remaining > 0 {
        let tenants = export_tenants(pool).await?;
        if tenants.is_empty() {
            break;
        }
        let mut progressed = false;
        for tenant in tenants {
            if remaining == 0 {
                break;
            }
            match process_next_motion_export(pool, store, tenant).await {
                Ok(Some(outcome)) => {
                    report.record(outcome);
                    remaining -= 1;
                    progressed = true;
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::error!(
                        tenant_id = %tenant,
                        error = %error,
                        "motion export sweep failed for a tenant"
                    );
                }
            }
        }
        if !progressed {
            break;
        }
    }
    Ok(report)
}
