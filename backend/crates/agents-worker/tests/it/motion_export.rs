//! M10/M11 worker proofs for Motion export jobs: lease claims, retry/backoff, cancellation with a
//! stub render child, stale-lease recovery, output verification, and terminal-write fencing.

use std::path::{Path, PathBuf};
use std::time::Duration;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_motion::{ENGINE_FINGERPRINT, ValidateOptions, validate_scene};
use agents_prism::scene_build_key;
use agents_storage::ObjectStore;
use agents_worker::files::delete_tenant_objects;
use agents_worker::motion::{
    EXPORT_ATTEMPT_CAP, ExportOutcome, RenderOutcome, VerifiedReport, claim_motion_export,
    complete_motion_export_success, export_cleanup_tenants, export_tenants,
    process_claimed_motion_export, process_next_motion_export, render_motion_artifacts,
    sweep_motion_export_cleanup_tenant,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{BoxError, enter_motion_enabled_test, motion_pilots_on, seed_tenant, test_urls};

const CHILD_FLAG: &str = "MOTION_EXPORT_TEST_CHILD";
const STUB_DIR: &str = "MOTION_EXPORT_TEST_STUB_DIR";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn scene(frames: i64) -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": frames, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": frames,
            "layers": [{
                "id": "dot", "type": "shape", "name": "Dot", "z": 1,
                "inFrame": 0, "outFrameExclusive": frames, "box": [900, 500, 120, 120],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }]
    })
}

fn build_keys(body: &str) -> Result<(String, String), BoxError> {
    let scene_value = validate_scene(body.as_bytes(), ValidateOptions { max_schema: 1 })?;
    let manifest = sha256_hex(body.as_bytes());
    let build = scene_build_key(&scene_value, body.as_bytes(), &Default::default(), None);
    Ok((manifest, build))
}

fn stub_script() -> &'static str {
    r#"#!/bin/sh
set -eu
DIR="$MOTION_EXPORT_TEST_STUB_DIR"
mkdir -p "$DIR"
printf 'x\n' >> "$DIR/invocations"
N=$(wc -l < "$DIR/invocations" | tr -d ' ')
if [ -f "$DIR/pause" ]; then
  printf '%s\n' "$$" > "$DIR/child.pid"
  while [ ! -f "$DIR/release" ]; do sleep 0.02; done
fi
if [ -f "$DIR/fail_next" ]; then
  rm -f "$DIR/fail_next"
  echo encode_failed >&2
  exit 1
fi
if [ -f "$DIR/fail_always" ]; then
  echo encode_failed >&2
  exit 1
fi
IN="$MOTION_RENDER_IN"
OUT="$MOTION_RENDER_OUT"
mkdir -p "$OUT"
SCENARIO=$(cat "$DIR/quota_scenario" 2>/dev/null || true)
if [ -n "$SCENARIO" ]; then
  printf '%s\n' "$$" > "$DIR/scenario_pid"
  case "$SCENARIO" in
    prepare)
      truncate -s 1073741824 "$OUT/poster.png"
      mkdir -p "$OUT/stills"
      truncate -s 1073741824 "$OUT/stills/part1.bin"
      truncate -s 1073741824 "$OUT/stills/part2.bin"
      printf 'written\n' > "$DIR/overflow_written"
      exec sleep 5
      ;;
    normalize)
      truncate -s 1073741824 "$OUT/audio.wav"
      truncate -s 1073741824 "$OUT/part1.tmp"
      truncate -s 1073741824 "$OUT/part2.tmp"
      printf 'written\n' > "$DIR/overflow_written"
      exec sleep 5
      ;;
    export)
      truncate -s 1073741824 "$OUT/film.mp4"
      truncate -s 1073741824 "$OUT/part1.tmp"
      truncate -s 1073741824 "$OUT/part2.tmp"
      printf 'written\n' > "$DIR/overflow_written"
      exec sleep 5
      ;;
    cancel)
      printf 'started\n' > "$DIR/scenario_started"
      exec sleep 5
      ;;
    timeout)
      truncate -s 1 "$OUT/film.mp4"
      exec sleep 5
      ;;
  esac
fi
PROFILE=$(sed -n 's/.*"profile":"\([^"]*\)".*/\1/p' "$IN/job.json")
FRAMES=$(sed -n 's/.*"frames":\[0,\([0-9]*\)\].*/\1/p' "$IN/job.json")
if [ "$PROFILE" = "prepare" ]; then
  if grep -q '"audio":true' "$IN/job.json"; then
    printf 'RIFF$\000\000\000WAVEfmt ' > "$OUT/audio.wav"
  else
    mkdir -p "$OUT/stills"
    cp "$DIR/poster.png" "$OUT/poster.png"
  fi
  exit 0
fi
if [ "$PROFILE" = "delivery1080" ]; then
  W=1920; H=1080; MIN=40.0
else
  W=1280; H=720; MIN=40.0
fi
DUR=$((FRAMES * 1000 / 30))
if grep -q '"audio":true' "$IN/job.json"; then
  AUDIO_OFFSET=0; AUDIO_SAMPLES=$((FRAMES * 1600)); AUDIO_STREAMS=1
else
  AUDIO_OFFSET=null; AUDIO_SAMPLES=null; AUDIO_STREAMS=0
fi
if [ -f "$DIR/bad_report" ]; then
  printf '{"verified":false}\n' > "$OUT/report.json"
elif [ -f "$DIR/missing_report_facts" ]; then
  printf '{"engineFingerprint":"%s","profile":"%s","width":%s,"height":%s,"frameCount":%s,"durationMs":%s,"codec":"h264","pixFmt":"yuv420p","minPsnr":%s,"audioOffsetSamples":null,"timingsMs":{"render":10,"encode":5,"verify":2,"total":17},"peakRssKiB":1024,"verified":true}\n' "$MOTION_ENCODER_FAKE" "$PROFILE" "$W" "$H" "$FRAMES" "$DUR" "$MIN" > "$OUT/report.json"
else
  BYTES=$((FRAMES * W * H * 4))
  printf '{"engineFingerprint":"%s","profile":"%s","width":%s,"height":%s,"frameCount":%s,"durationMs":%s,"codec":"h264","pixFmt":"yuv420p","minPsnr":%s,"audioOffsetSamples":%s,"decodedFrames":%s,"decodedBytes":%s,"decodedAudioSamples":%s,"audioStreamCount":%s,"unexpectedStreams":0,"blankFrames":0,"timingsMs":{"render":10,"encode":5,"verify":2,"total":17},"peakRssKiB":1024,"verified":true}\n' "$MOTION_ENCODER_FAKE" "$PROFILE" "$W" "$H" "$FRAMES" "$DUR" "$MIN" "$AUDIO_OFFSET" "$FRAMES" "$BYTES" "$AUDIO_SAMPLES" "$AUDIO_STREAMS" > "$OUT/report.json"
fi
printf '\000\000\000\030ftypisom\000\000\000\000isom' > "$OUT/film.mp4"
exit 0
"#
}

fn build_stub(dir: &Path) -> Result<PathBuf, BoxError> {
    let path = dir.join("stub-render.sh");
    std::fs::write(&path, stub_script())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(path)
}

async fn enter_stub_env(
    test_name: &str,
    extra_env: &[(&str, &str)],
) -> Result<Option<PathBuf>, BoxError> {
    if std::env::var(CHILD_FLAG).ok().as_deref() == Some(test_name) {
        return Ok(Some(PathBuf::from(
            std::env::var(STUB_DIR).unwrap_or_default(),
        )));
    }
    if test_urls()?.is_none() {
        return Ok(None);
    }
    let dir = std::env::temp_dir().join(format!(
        "motion-export-stub-{}-{}",
        Uuid::now_v7().simple(),
        std::process::id()
    ));
    std::fs::create_dir_all(&dir)?;
    let pause_dir = dir.join("stage-pause");
    std::fs::create_dir_all(&pause_dir)?;
    let stub = build_stub(&dir)?;
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&tmp)?;
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env(CHILD_FLAG, test_name)
        .env(STUB_DIR, &dir)
        .env("MOTION_EXPORT_TEST_PAUSE_DIR", &pause_dir)
        .env("MOTION_RENDER_BIN", &stub)
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "30000")
        .env("TMPDIR", &tmp)
        .env("MOTION_ENCODER_FAKE", ENGINE_FINGERPRINT);
    motion_pilots_on(&mut command);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = command.output().await?;
    let status = output.status;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        status.success(),
        "motion export child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(None)
}

async fn enter_stub(test_name: &str) -> Result<Option<PathBuf>, BoxError> {
    enter_stub_env(test_name, &[]).await
}

#[derive(Debug, sqlx::FromRow)]
struct ExportRow {
    status: String,
    stage: Option<String>,
    attempts: i32,
    error_code: Option<String>,
    error_reason: Option<String>,
    output_object_key: Option<String>,
    output_sha256: Option<String>,
    output_bytes: Option<i64>,
    output_duration_ms: Option<i64>,
    output_expired_at: Option<DateTime<Utc>>,
    lease_token: Option<Uuid>,
    verification_json: Option<Value>,
}

struct Fx {
    app: DbPool,
    maint: DbPool,
    migrator: DbPool,
    tenant: TenantId,
    user: UserId,
    store: ObjectStore,
    storage_root: PathBuf,
    stub_dir: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage_root);
    }
}

impl Fx {
    async fn new(suffix: &str, stub_dir: PathBuf) -> Result<Option<Self>, BoxError> {
        if !enter_motion_enabled_test().await? {
            return Ok(None);
        }
        let Some((migrator_url, app_url, maint_url)) = test_urls()? else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let app = DbPool::connect(&app_url, 8).await?;
        let maint = DbPool::connect(&maint_url, 8).await?;
        let tenant = TenantId::new();
        let user = UserId::new();
        seed_tenant(&app, tenant, user, suffix).await?;
        {
            let mut tx = migrator.begin_tenant(tenant, Some(user)).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
                 VALUES ($1, $2, $3, 'editor', 'active')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .execute(tx.conn())
            .await?;
            let role_id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
                 VALUES ($1, $2, 'editor', 'Editor', ARRAY['prism.view', 'prism.edit'])",
            )
            .bind(role_id)
            .bind(tenant.as_uuid())
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .bind(role_id)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let storage_root =
            std::env::temp_dir().join(format!("motion-export-store-{}-{}", suffix, tenant));
        std::fs::create_dir_all(&storage_root)?;
        let store = ObjectStore::local(&storage_root);
        Ok(Some(Self {
            app,
            maint,
            migrator,
            tenant,
            user,
            store,
            storage_root,
            stub_dir,
        }))
    }

    fn invocations(&self) -> usize {
        std::fs::read_to_string(self.stub_dir.join("invocations"))
            .map(|text| text.lines().filter(|line| !line.is_empty()).count())
            .unwrap_or(0)
    }

    fn touch(&self, name: &str) -> Result<(), BoxError> {
        std::fs::write(self.stub_dir.join(name), b"1")?;
        Ok(())
    }

    async fn create_prism(&self, frames: i64) -> Result<(Uuid, String, String), BoxError> {
        let prism_id = Uuid::now_v7();
        let body = scene(frames).to_string();
        let content_sha = sha256_hex(body.as_bytes());
        let (manifest, build) = build_keys(&body)?;
        assert_eq!(manifest, content_sha);
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'motion', 'Motion Export', 1, now(), now())",
        )
        .bind(prism_id)
        .bind(self.tenant.as_uuid())
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, 'prism', $3, 'user', $4, 'edit') \
             ON CONFLICT (tenant_id, resource_kind, resource_id, principal_kind, principal_id) \
             DO UPDATE SET access_level = 'edit'",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        let manifest_key = format!(
            "tenants/{}/prisms/{prism_id}/versions/1/manifest.json",
            self.tenant
        );
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
                design_snapshot_json, entry_file, language, saved_by_person, validation_status, origin) \
             VALUES ($1, $2, $3, 1, $4, $5, $6, NULL, 'motion.json', 'json', true, 'ok', 'person')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(manifest_key)
        .bind(&content_sha)
        .bind(&body)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        reaudit::seed_ready_source_artifact(self, prism_id, &content_sha, &build).await?;
        Ok((prism_id, content_sha, build))
    }

    async fn reset_artifact_for_render(&self, prism_id: Uuid) -> Result<(), BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts \
             SET state = 'pending', build_key = NULL, poster_sha256 = NULL, \
                 poster_width = NULL, poster_height = NULL, approved_at = NULL, \
                 attempts = 0, error_code = NULL, updated_at = now() \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one parameter per seeded export column under test"
    )]
    async fn seed_export(
        &self,
        prism_id: Uuid,
        content_sha: &str,
        build_key: &str,
        profile: &str,
        frames: i32,
        status: &str,
        attempts: i32,
        lease_expires_at: Option<DateTime<Utc>>,
    ) -> Result<Uuid, BoxError> {
        let id = Uuid::now_v7();
        let token = (status == "running").then(Uuid::now_v7);
        let stage = (status == "running").then_some("rendering");
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prism_motion_exports \
               (id, tenant_id, prism_id, version, requester_user_id, request_id, format, profile, \
                audio_config, manifest_sha256, build_key, engine_fingerprint, status, stage, \
                attempts, total_frames, lease_token, lease_expires_at, run_after) \
             VALUES ($1, $2, $3, 1, $4, 'req-test', 'mp4', $5, 'none', $6, $7, $8, $9, $10, \
                     $11, $12, $13, $14, now())",
        )
        .bind(id)
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(self.user.as_uuid())
        .bind(profile)
        .bind(content_sha)
        .bind(build_key)
        .bind(ENGINE_FINGERPRINT)
        .bind(status)
        .bind(stage)
        .bind(attempts)
        .bind(frames)
        .bind(token)
        .bind(lease_expires_at)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_motion_export_requests \
               (tenant_id, prism_id, export_id, requester_user_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(id)
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn export(&self, id: Uuid) -> Result<Option<ExportRow>, BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT status, stage, attempts, error_code, error_reason, output_object_key, \
                    output_sha256, output_bytes, output_duration_ms, output_expired_at, \
                    lease_token, verification_json \
             FROM prism_motion_exports WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one parameter per seeded finished export column under test"
    )]
    async fn seed_finished_export(
        &self,
        prism_id: Uuid,
        content_sha: &str,
        build_key: &str,
        profile: &str,
        status: &str,
        output: Option<&[u8]>,
        expires_in_secs: Option<i64>,
    ) -> Result<(Uuid, Option<String>), BoxError> {
        let id = Uuid::now_v7();
        let sha = output.map(sha256_hex);
        let key = sha.as_deref().map(|sha| {
            agents_prism::motion_export_object_key(
                &self.tenant.as_uuid().to_string(),
                &id.to_string(),
                sha,
            )
        });
        if let (Some(bytes), Some(key)) = (output, key.as_deref()) {
            self.store
                .put(key, bytes, "video/mp4")
                .await
                .map_err(|_| "store output")?;
        }
        let succeeded = status == "succeeded";
        let failed = status == "failed";
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prism_motion_exports \
               (id, tenant_id, prism_id, version, requester_user_id, request_id, format, profile, \
                audio_config, manifest_sha256, build_key, engine_fingerprint, status, attempts, \
                total_frames, completed_frames, run_after, error_code, error_reason, \
                output_object_key, output_sha256, output_bytes, output_duration_ms, \
                expires_at, created_at, updated_at, completed_at) \
             VALUES ($1, $2, $3, 1, $4, 'req-test', 'mp4', $5, 'none', $6, $7, $8, $9, 1, \
                     90, $10, now(), $11, $12, $13, $14, $15, $16, \
                     CASE WHEN $17::bigint IS NULL THEN NULL \
                          ELSE now() + make_interval(secs => $17::bigint) END, \
                     now(), now(), CASE WHEN $9 <> 'queued' THEN now() ELSE NULL END)",
        )
        .bind(id)
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(self.user.as_uuid())
        .bind(profile)
        .bind(content_sha)
        .bind(build_key)
        .bind(ENGINE_FINGERPRINT)
        .bind(status)
        .bind(if succeeded { 90_i32 } else { 0_i32 })
        .bind(failed.then_some("internal"))
        .bind(failed.then_some("encode_failed"))
        .bind(key.as_deref())
        .bind(sha.as_deref())
        .bind(output.map(|bytes| i64::try_from(bytes.len()).unwrap_or(0)))
        .bind(succeeded.then_some(3_000_i64))
        .bind(expires_in_secs)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_motion_export_requests \
               (tenant_id, prism_id, export_id, requester_user_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(id)
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok((id, key))
    }

    async fn deletion_keys(&self) -> Result<Vec<String>, BoxError> {
        let keys = sqlx::query_scalar(
            "SELECT object_key FROM object_deletions WHERE tenant_id = $1 ORDER BY created_at, id",
        )
        .bind(self.tenant.as_uuid())
        .fetch_all(self.maint.raw_pool())
        .await?;
        Ok(keys)
    }

    async fn usage_count(&self, export_id: Uuid) -> Result<i64, BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM prism_motion_export_usage \
             WHERE tenant_id = $1 AND export_id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(export_id)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(count)
    }
}

#[tokio::test]
async fn motion_export_claims_once_and_verifies_output() -> Result<(), BoxError> {
    let stub_dir = match enter_stub("motion_export_claims_once_and_verifies_output").await? {
        Some(dir) => dir,
        None => return Ok(()),
    };
    let Some(fx) = Fx::new("claims", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let (first, second) = tokio::join!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant),
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant),
    );
    let first = first?;
    let second = second?;
    assert!(
        matches!(
            (first, second),
            (Some(ExportOutcome::Succeeded), None) | (None, Some(ExportOutcome::Succeeded))
        ),
        "two concurrent claims rendered more than once: {first:?} {second:?}"
    );
    assert_eq!(fx.invocations(), 1, "render child ran more than once");
    let row = fx.export(job).await?.ok_or("export row missing")?;
    assert_eq!(row.status, "succeeded");
    assert_eq!(row.stage, None);
    assert_eq!(row.attempts, 1);
    assert_eq!(row.error_code, None);
    assert_eq!(row.output_bytes, Some(20));
    assert_eq!(row.output_duration_ms, Some(3_000));
    assert!(row.output_sha256.is_some());
    assert_eq!(row.lease_token, None);
    let report = row.verification_json.unwrap_or(Value::Null);
    assert_eq!(report.get("frameCount").and_then(Value::as_u64), Some(90));
    assert_eq!(report.get("codec").and_then(Value::as_str), Some("h264"));
    assert_eq!(fx.usage_count(job).await?, 1);
    let day = Utc::now().date_naive();
    let pilot_rows: Vec<(String, String, Vec<i64>, i64)> = sqlx::query_as(
        "SELECT metric, dimension, bucket_counts, error_count \
         FROM read_motion_pilot_histograms($1, $2)",
    )
    .bind(day)
    .bind(day)
    .fetch_all(fx.app.raw_pool())
    .await?;
    let recorded = |metric: &str| -> i64 {
        pilot_rows
            .iter()
            .filter(|(name, dimension, _, _)| name == metric && dimension == "proof720")
            .flat_map(|(_, _, buckets, _)| buckets.iter().copied())
            .sum()
    };
    assert!(recorded("export_queue_ms") >= 1, "queue timing missing");
    assert!(recorded("export_render_ms") >= 1, "render timing missing");
    assert!(recorded("export_peak_rss_bytes") >= 1, "peak RSS missing");
    let key = row
        .output_object_key
        .as_deref()
        .ok_or("verified output object key missing")?;
    assert!(
        fx.storage_root.join(key).is_file(),
        "verified output object missing"
    );
    let downloaded = fx.store.get(key).await.map_err(|_| "read output")?;
    assert_eq!(
        sha256_hex(&downloaded),
        row.output_sha256.as_deref().unwrap_or("")
    );
    assert_eq!(downloaded.len() as i64, row.output_bytes.unwrap_or(0));
    Ok(())
}

#[tokio::test]
async fn motion_export_retries_transient_failure_then_caps() -> Result<(), BoxError> {
    let stub_dir = match enter_stub("motion_export_retries_transient_failure_then_caps").await? {
        Some(dir) => dir,
        None => return Ok(()),
    };
    let Some(fx) = Fx::new("retry", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    fx.touch("fail_next")?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Retried));
    let row = fx.export(job).await?.ok_or("export row missing")?;
    assert_eq!(row.status, "queued");
    assert_eq!(row.attempts, 1);
    assert_eq!(row.error_code, None);
    assert!(row.lease_token.is_none());
    // Backoff: an immediate tick must not claim the same job again.
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        None
    );
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports SET run_after = now() - INTERVAL '1 second' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Succeeded));
    let row = fx.export(job).await?.ok_or("export row missing")?;
    assert_eq!(row.status, "succeeded");
    assert_eq!(row.attempts, 2);

    // Negative control: a persistently failing job reaches the attempt cap and fails safely.
    let failing = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    fx.touch("fail_always")?;
    for attempt in 1..=EXPORT_ATTEMPT_CAP {
        {
            let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
            sqlx::query(
                "UPDATE prism_motion_exports SET run_after = now() - INTERVAL '1 second' \
                 WHERE tenant_id = $1 AND id = $2",
            )
            .bind(fx.tenant.as_uuid())
            .bind(failing)
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
        let expected = if attempt < EXPORT_ATTEMPT_CAP {
            ExportOutcome::Retried
        } else {
            ExportOutcome::Failed
        };
        assert_eq!(outcome, Some(expected), "attempt {attempt}");
    }
    let row = fx
        .export(failing)
        .await?
        .ok_or("failed export row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.attempts, EXPORT_ATTEMPT_CAP);
    assert_eq!(row.error_code.as_deref(), Some("internal"));
    assert_eq!(row.error_reason.as_deref(), Some("encode_failed"));
    assert!(row.output_sha256.is_none());
    assert_eq!(fx.usage_count(failing).await?, 0);
    Ok(())
}

#[tokio::test]
async fn motion_export_cancellation_kills_child_and_cleans_temp() -> Result<(), BoxError> {
    let stub_dir =
        match enter_stub("motion_export_cancellation_kills_child_and_cleans_temp").await? {
            Some(dir) => dir,
            None => return Ok(()),
        };
    let Some(fx) = Fx::new("cancel", stub_dir.clone()).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    fx.touch("pause")?;
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let handle =
        tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await });
    let pid_path = stub_dir.join("child.pid");
    let mut child_pid = None;
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(&pid_path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            child_pid = Some(pid);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let child_pid = child_pid.ok_or("stub child never started")?;
    // Cancellation mirrors the API route: terminal cancelled winner, no partial output.
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'cancelled', cancel_requested = true, stage = NULL, \
                 lease_token = NULL, lease_expires_at = NULL, completed_at = now(), updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let outcome = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .map_err(|_| "cancel did not stop export")???;
    assert_eq!(outcome, Some(ExportOutcome::Cancelled));
    let row = fx
        .export(job)
        .await?
        .ok_or("cancelled export row missing")?;
    assert_eq!(row.status, "cancelled");
    assert!(row.output_sha256.is_none());
    assert_eq!(fx.usage_count(job).await?, 0);
    let mut gone = false;
    for _ in 0..100 {
        if !Path::new("/proc").join(child_pid.to_string()).exists() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(gone, "cancelled export child {child_pid} is still alive");
    let tmp = fx.stub_dir.join("tmp");
    let leftover = std::fs::read_dir(&tmp)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("rantai-motion-export-")
                })
                .count()
        })
        .unwrap_or(0);
    assert_eq!(leftover, 0, "cancelled export left temporary files");
    Ok(())
}

#[tokio::test]
async fn motion_export_reclaims_stale_lease_only() -> Result<(), BoxError> {
    let stub_dir = match enter_stub("motion_export_reclaims_stale_lease_only").await? {
        Some(dir) => dir,
        None => return Ok(()),
    };
    let Some(fx) = Fx::new("stale", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let stale = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "proof720",
            90,
            "running",
            1,
            Some(Utc::now() - ChronoDuration::minutes(5)),
        )
        .await?;
    let live = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            90,
            "running",
            1,
            Some(Utc::now() + ChronoDuration::minutes(5)),
        )
        .await?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Succeeded));
    let stale_row = fx.export(stale).await?.ok_or("stale row missing")?;
    assert_eq!(stale_row.status, "succeeded");
    assert_eq!(stale_row.attempts, 2);
    let live_row = fx.export(live).await?.ok_or("live row missing")?;
    assert_eq!(live_row.status, "running");
    assert_eq!(live_row.attempts, 1);
    assert_eq!(fx.invocations(), 1, "live lease was rendered again");
    Ok(())
}

#[tokio::test]
async fn motion_export_rejects_bad_report_without_usage() -> Result<(), BoxError> {
    let stub_dir = match enter_stub("motion_export_rejects_bad_report_without_usage").await? {
        Some(dir) => dir,
        None => return Ok(()),
    };
    let Some(fx) = Fx::new("verify", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    fx.touch("bad_report")?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed));
    let row = fx.export(job).await?.ok_or("bad export row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_code.as_deref(), Some("internal"));
    assert_eq!(row.error_reason.as_deref(), Some("verify_failed"));
    assert!(row.output_sha256.is_none());
    assert_eq!(fx.usage_count(job).await?, 0);
    Ok(())
}

#[tokio::test]
async fn motion_export_rejects_report_missing_mandatory_facts() -> Result<(), BoxError> {
    let stub_dir = match enter_stub("motion_export_rejects_report_missing_mandatory_facts").await? {
        Some(dir) => dir,
        None => return Ok(()),
    };
    let Some(fx) = Fx::new("verify-facts", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    fx.touch("missing_report_facts")?;
    let outcome = process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?;
    assert_eq!(outcome, Some(ExportOutcome::Failed));
    let row = fx
        .export(job)
        .await?
        .ok_or("missing-facts export row missing")?;
    assert_eq!(row.status, "failed");
    assert_eq!(row.error_reason.as_deref(), Some("verify_failed"));
    assert!(row.output_sha256.is_none());
    assert_eq!(fx.usage_count(job).await?, 0);
    Ok(())
}

#[tokio::test]
async fn motion_export_success_fence_rejects_lost_lease() -> Result<(), BoxError> {
    let stub_dir = match enter_stub("motion_export_success_fence_rejects_lost_lease").await? {
        Some(dir) => dir,
        None => return Ok(()),
    };
    let Some(fx) = Fx::new("fence", stub_dir).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let cancelled = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let claim = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("claim missing")?;
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'cancelled', cancel_requested = true, stage = NULL, \
                 lease_token = NULL, lease_expires_at = NULL, completed_at = now(), updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(cancelled)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let report = VerifiedReport {
        sanitized: json!({"verified": true}),
        render_ms: 17,
        duration_ms: 3_000,
        peak_rss_bytes: Some(1024 * 1024),
    };
    let wrote = complete_motion_export_success(
        &fx.maint,
        &claim,
        "tenants/t/motion/exports/job/film.mp4",
        &"a".repeat(64),
        20,
        &report,
    )
    .await?;
    assert!(!wrote, "stale/cancelled worker wrote a terminal success");
    let row = fx
        .export(cancelled)
        .await?
        .ok_or("cancelled fence row missing")?;
    assert_eq!(row.status, "cancelled");
    assert!(row.output_sha256.is_none());
    assert_eq!(fx.usage_count(cancelled).await?, 0);

    // Positive control: a still-live claim writes success and exactly one usage record.
    let live = fx
        .seed_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    let live_claim = claim_motion_export(&fx.maint, fx.tenant)
        .await?
        .ok_or("live claim missing")?;
    let live_key = agents_prism::motion_export_staging_object_key(
        &fx.tenant.as_uuid().to_string(),
        &live.to_string(),
        &live_claim.lease_token.to_string(),
        &"b".repeat(64),
    );
    {
        let mut tx = fx.maint.begin_tenant(fx.tenant, None).await?;
        let updated = sqlx::query(
            "UPDATE prism_motion_export_staging \
             SET object_key = $3, state = 'uploading' \
             WHERE tenant_id = $1 AND lease_token = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(live_claim.lease_token)
        .bind(&live_key)
        .execute(tx.conn())
        .await?
        .rows_affected();
        tx.commit().await?;
        assert_eq!(updated, 1, "staging row must accept the attempt key");
    }
    let wrote = complete_motion_export_success(
        &fx.maint,
        &live_claim,
        &live_key,
        &"b".repeat(64),
        20,
        &report,
    )
    .await?;
    assert!(wrote, "live claim was refused by its own fence");
    let row = fx.export(live).await?.ok_or("live fence row missing")?;
    assert_eq!(row.status, "succeeded");
    assert!(row.output_sha256.is_some());
    assert_eq!(fx.usage_count(live).await?, 1);
    Ok(())
}

#[tokio::test]
async fn motion_export_expired_output_cleans_once_under_concurrent_sweeps() -> Result<(), BoxError>
{
    let Some(fx) = Fx::new("cleanup-expired", PathBuf::new()).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let expired_bytes = b"expired-mp4-bytes".to_vec();
    let live_bytes = b"live-mp4-bytes".to_vec();
    let (expired, expired_key) = fx
        .seed_finished_export(
            prism_id,
            &manifest,
            &build,
            "proof720",
            "succeeded",
            Some(&expired_bytes),
            Some(-60),
        )
        .await?;
    let (live, live_key) = fx
        .seed_finished_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            "succeeded",
            Some(&live_bytes),
            Some(3_600),
        )
        .await?;
    let expired_key = expired_key.ok_or("expired output key missing")?;
    let live_key = live_key.ok_or("live output key missing")?;

    let (first, second) = tokio::join!(
        sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50),
        sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50),
    );
    let cleaned = first?;
    let other = second?;
    assert_eq!(
        cleaned.expired + other.expired,
        1,
        "two concurrent sweeps must clean the expired output once"
    );
    let again = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(again.expired, 0, "cleanup is not idempotent");
    assert_eq!(fx.deletion_keys().await?, vec![expired_key.clone()]);

    let expired_row = fx.export(expired).await?.ok_or("expired row missing")?;
    assert_eq!(expired_row.status, "succeeded");
    assert!(expired_row.output_expired_at.is_some());
    assert_eq!(
        expired_row.output_object_key.as_deref(),
        Some(expired_key.as_str())
    );
    let live_row = fx.export(live).await?.ok_or("live row missing")?;
    assert!(live_row.output_expired_at.is_none());
    assert_eq!(
        live_row.output_object_key.as_deref(),
        Some(live_key.as_str())
    );

    // The queued key goes through the existing file sweep once; the unexpired MP4 stays.
    let (_, queued_store): (String, Option<Uuid>) =
        sqlx::query_as("SELECT object_key, store_id FROM object_deletions WHERE tenant_id = $1")
            .bind(fx.tenant.as_uuid())
            .fetch_one(fx.maint.raw_pool())
            .await?;
    let store_id = match queued_store {
        Some(id) => id,
        None => {
            let id = Uuid::now_v7();
            sqlx::query(
                "UPDATE object_deletions SET store_id = $2 \
                 WHERE tenant_id = $1 AND object_key = $3 AND store_id IS NULL",
            )
            .bind(fx.tenant.as_uuid())
            .bind(id)
            .bind(&expired_key)
            .execute(fx.migrator.raw_pool())
            .await?;
            id
        }
    };
    let report = delete_tenant_objects(&fx.maint, &fx.store, store_id, fx.tenant).await?;
    assert_eq!(report.deleted, 1, "the expired MP4 was not deleted once");
    assert!(!fx.storage_root.join(&expired_key).is_file());
    assert!(fx.storage_root.join(&live_key).is_file());
    assert!(fx.deletion_keys().await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn motion_export_unexpired_output_is_untouched() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("cleanup-live", PathBuf::new()).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let (live, live_key) = fx
        .seed_finished_export(
            prism_id,
            &manifest,
            &build,
            "proof720",
            "succeeded",
            Some(b"live-mp4-bytes"),
            Some(3_600),
        )
        .await?;
    let live_key = live_key.ok_or("live output key missing")?;
    let report = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(report.expired, 0);
    let row = fx.export(live).await?.ok_or("live row missing")?;
    assert!(row.output_expired_at.is_none());
    assert_eq!(row.output_object_key.as_deref(), Some(live_key.as_str()));
    assert!(fx.deletion_keys().await?.is_empty());
    assert!(fx.storage_root.join(&live_key).is_file());
    Ok(())
}

#[tokio::test]
async fn motion_export_cleanup_removes_abandoned_and_deleted_prism_outputs() -> Result<(), BoxError>
{
    let Some(fx) = Fx::new("cleanup-abandoned", PathBuf::new()).await? else {
        return Ok(());
    };
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let (failed, failed_key) = fx
        .seed_finished_export(
            prism_id,
            &manifest,
            &build,
            "proof720",
            "failed",
            Some(b"failed-partial"),
            None,
        )
        .await?;
    let (cancelled, cancelled_key) = fx
        .seed_finished_export(
            prism_id,
            &manifest,
            &build,
            "delivery1080",
            "cancelled",
            Some(b"cancelled-partial"),
            None,
        )
        .await?;
    let (deleted_prism, _, _) = fx.create_prism(90).await?;
    let (orphaned, orphaned_key) = fx
        .seed_finished_export(
            deleted_prism,
            &manifest,
            &build,
            "proof720",
            "succeeded",
            Some(b"deleted-prism-mp4"),
            Some(3_600),
        )
        .await?;
    let (hard_deleted_prism, _, _) = fx.create_prism(90).await?;
    let (_, hard_deleted_key) = fx
        .seed_finished_export(
            hard_deleted_prism,
            &manifest,
            &build,
            "proof720",
            "succeeded",
            Some(b"hard-deleted-mp4"),
            Some(3_600),
        )
        .await?;
    let (live, live_key) = fx
        .seed_finished_export(
            prism_id,
            &manifest,
            &build,
            "proof720",
            "succeeded",
            Some(b"still-live-mp4"),
            Some(3_600),
        )
        .await?;
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query("UPDATE prisms SET deleted_at = now() WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(deleted_prism)
            .execute(tx.conn())
            .await?;
        sqlx::query("DELETE FROM prisms WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(hard_deleted_prism)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let report = sweep_motion_export_cleanup_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(report.expired, 3);
    let failed_key = failed_key.ok_or("failed key missing")?;
    let cancelled_key = cancelled_key.ok_or("cancelled key missing")?;
    let orphaned_key = orphaned_key.ok_or("orphaned key missing")?;
    let hard_deleted_key = hard_deleted_key.ok_or("hard-deleted key missing")?;
    let live_key = live_key.ok_or("live key missing")?;
    let mut keys = fx.deletion_keys().await?;
    keys.sort();
    let mut expected = vec![failed_key, cancelled_key, orphaned_key, hard_deleted_key];
    expected.sort();
    assert_eq!(keys, expected);
    assert!(!keys.contains(&live_key));
    for id in [failed, cancelled, orphaned] {
        let row = fx.export(id).await?.ok_or("cleaned row missing")?;
        assert!(row.output_expired_at.is_some());
    }
    let live_row = fx.export(live).await?.ok_or("live row missing")?;
    assert!(live_row.output_expired_at.is_none());
    Ok(())
}

#[tokio::test]
async fn export_sweep_due_tenants_only_returns_tenants_with_due_work() -> Result<(), BoxError> {
    let Some(due) = Fx::new("due-export", PathBuf::new()).await? else {
        return Ok(());
    };
    let Some(exhausted) = Fx::new("due-export-exhausted", PathBuf::new()).await? else {
        return Ok(());
    };
    let Some(live) = Fx::new("due-export-live", PathBuf::new()).await? else {
        return Ok(());
    };
    let Some(future) = Fx::new("due-export-future", PathBuf::new()).await? else {
        return Ok(());
    };
    let Some(idle) = Fx::new("due-export-idle", PathBuf::new()).await? else {
        return Ok(());
    };
    let stale_at = Utc::now() - ChronoDuration::minutes(10);
    let live_at = Utc::now() + ChronoDuration::minutes(10);

    let (due_prism, manifest, build) = due.create_prism(90).await?;
    due.seed_export(
        due_prism,
        &manifest,
        &build,
        "proof720",
        90,
        "running",
        1,
        Some(stale_at),
    )
    .await?;

    // An exhausted stale running export still needs the sweep to settle it as failed.
    let (exhausted_prism, exhausted_manifest, exhausted_build) = exhausted.create_prism(90).await?;
    exhausted
        .seed_export(
            exhausted_prism,
            &exhausted_manifest,
            &exhausted_build,
            "proof720",
            90,
            "running",
            EXPORT_ATTEMPT_CAP,
            Some(stale_at),
        )
        .await?;

    // A live lease is not due.
    let (live_prism, live_manifest, live_build) = live.create_prism(90).await?;
    live.seed_export(
        live_prism,
        &live_manifest,
        &live_build,
        "proof720",
        90,
        "running",
        1,
        Some(live_at),
    )
    .await?;

    // A queued export whose run_after is in the future is not due.
    let (future_prism, future_manifest, future_build) = future.create_prism(90).await?;
    let future_export = future
        .seed_export(
            future_prism,
            &future_manifest,
            &future_build,
            "proof720",
            90,
            "queued",
            0,
            None,
        )
        .await?;
    {
        let mut tx = future.app.begin_tenant(future.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_exports SET run_after = now() + INTERVAL '10 minutes' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(future.tenant.as_uuid())
        .bind(future_export)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let tenants = export_tenants(&due.maint).await?;
    assert!(
        tenants.contains(&due.tenant),
        "due tenant missing: {tenants:?}"
    );
    assert!(
        tenants.contains(&exhausted.tenant),
        "exhausted stale tenant missing: {tenants:?}"
    );
    assert!(
        !tenants.contains(&live.tenant),
        "live lease tenant was returned: {tenants:?}"
    );
    assert!(
        !tenants.contains(&future.tenant),
        "future run_after tenant was returned: {tenants:?}"
    );
    assert!(
        !tenants.contains(&idle.tenant),
        "idle tenant was returned: {tenants:?}"
    );
    Ok(())
}

#[tokio::test]
async fn export_cleanup_due_tenants_only_returns_tenants_with_due_work() -> Result<(), BoxError> {
    let Some(due) = Fx::new("due-cleanup", PathBuf::new()).await? else {
        return Ok(());
    };
    let Some(live) = Fx::new("due-cleanup-live", PathBuf::new()).await? else {
        return Ok(());
    };
    let Some(idle) = Fx::new("due-cleanup-idle", PathBuf::new()).await? else {
        return Ok(());
    };

    let (due_prism, due_manifest, due_build) = due.create_prism(90).await?;
    due.seed_finished_export(
        due_prism,
        &due_manifest,
        &due_build,
        "proof720",
        "succeeded",
        Some(b"expired-mp4-bytes"),
        Some(-60),
    )
    .await?;

    let (live_prism, live_manifest, live_build) = live.create_prism(90).await?;
    live.seed_finished_export(
        live_prism,
        &live_manifest,
        &live_build,
        "proof720",
        "succeeded",
        Some(b"live-mp4-bytes"),
        Some(3_600),
    )
    .await?;

    let tenants = export_cleanup_tenants(&due.maint).await?;
    assert!(
        tenants.contains(&due.tenant),
        "due tenant missing: {tenants:?}"
    );
    assert!(
        !tenants.contains(&live.tenant),
        "unexpired output tenant was returned: {tenants:?}"
    );
    assert!(
        !tenants.contains(&idle.tenant),
        "idle tenant was returned: {tenants:?}"
    );
    Ok(())
}

#[path = "motion_export_audit.rs"]
mod audit;

#[path = "motion_export_reaudit/mod.rs"]
mod reaudit;

fn set_quota_scenario(stub_dir: &Path, scenario: Option<&str>) -> Result<(), BoxError> {
    let path = stub_dir.join("quota_scenario");
    match scenario {
        Some(value) => std::fs::write(path, value)?,
        None => {
            if path.exists() {
                std::fs::remove_file(path)?;
            }
        }
    }
    for marker in ["overflow_written", "scenario_started", "scenario_pid"] {
        let path = stub_dir.join(marker);
        if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn assert_no_render_roots(tmp: &Path) -> Result<(), BoxError> {
    if let Ok(entries) = std::fs::read_dir(tmp) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.starts_with("rantai-motion-"),
                "temporary render root was not removed: {name}"
            );
        }
    }
    Ok(())
}

async fn assert_scenario_teardown(stub_dir: &Path, tmp: &Path) -> Result<(), BoxError> {
    assert!(
        stub_dir.join("overflow_written").is_file(),
        "child never reached the over-quota state"
    );
    let pid: u32 = std::fs::read_to_string(stub_dir.join("scenario_pid"))?
        .trim()
        .parse()?;
    tokio::task::yield_now().await;
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "over-quota child process {pid} was not torn down"
    );
    assert_no_render_roots(tmp)
}

async fn seed_audio_export(
    fx: &Fx,
    prism_id: Uuid,
    manifest: &str,
    build: &str,
) -> Result<Uuid, BoxError> {
    let job = fx
        .seed_export(prism_id, manifest, build, "proof720", 90, "queued", 0, None)
        .await?;
    let raw = b"raw-audio-bytes";
    let project_id = Uuid::now_v7();
    let file_id = Uuid::now_v7();
    let audio_key = format!(
        "tenants/{}/projects/{project_id}/files/{file_id}/bed.wav",
        fx.tenant.as_uuid()
    );
    fx.store
        .put(&audio_key, raw, "audio/wav")
        .await
        .map_err(|_| "put raw audio")?;
    let size = i64::try_from(raw.len()).unwrap_or(0);
    let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
    sqlx::query(
        "INSERT INTO projects (id, tenant_id, owner_user_id, name, created_at, updated_at) \
         VALUES ($1, $2, $3, 'Worker audio', now(), now())",
    )
    .bind(project_id)
    .bind(fx.tenant.as_uuid())
    .bind(fx.user.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO project_files \
           (id, tenant_id, project_id, filename, content_type, size_bytes, object_key, \
            uploaded_by_user_id, source_kind) \
         VALUES ($1, $2, $3, 'bed.wav', 'audio/wav', $4, $5, $6, 'file')",
    )
    .bind(file_id)
    .bind(fx.tenant.as_uuid())
    .bind(project_id)
    .bind(size)
    .bind(&audio_key)
    .bind(fx.user.as_uuid())
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE prism_motion_exports \
         SET audio_config = $3, audio_object_key = $4, audio_mime = 'audio/wav', \
             audio_byte_size = $5, audio_sha256 = NULL, audio_file_id = $6, \
             audio_source_kind = 'project_file', audio_authorized_user_id = $7 \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job)
    .bind(format!("object:{audio_key}:{size}"))
    .bind(&audio_key)
    .bind(size)
    .bind(file_id)
    .bind(fx.user.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(job)
}

#[tokio::test]
async fn aggregate_output_is_bounded_during_render() -> Result<(), BoxError> {
    const CHILD: &str = "MOTION_N08_TEST_CHILD";
    if std::env::var(CHILD).ok().as_deref() != Some("1") {
        if test_urls()?.is_none() {
            return Ok(());
        }
        let dir = std::env::temp_dir().join(format!(
            "motion-n08-test-{}-{}",
            Uuid::now_v7().simple(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("tmp");
        std::fs::create_dir_all(&tmp)?;
        let stub = build_stub(&dir)?;
        let golden = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agents-motion/tests/golden/sola-f000.png");
        std::fs::copy(golden, dir.join("poster.png"))?;
        let exe = std::env::current_exe()?;
        let output = tokio::process::Command::new(exe)
            .args(["aggregate_output_is_bounded_during_render", "--nocapture"])
            .env(CHILD, "1")
            .env(STUB_DIR, &dir)
            .env("MOTION_RENDER_BIN", &stub)
            .env("MOTION_RENDER_SKIP_SELFTEST", "1")
            .env("MOTION_RENDER_TIMEOUT_MS", "1000")
            .env("TMPDIR", &tmp)
            .env("MOTION_ENCODER_FAKE", ENGINE_FINGERPRINT)
            .output()
            .await?;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            output.status.success(),
            "N08 child failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return Ok(());
    }
    let stub_dir = PathBuf::from(std::env::var(STUB_DIR)?);
    let tmp = PathBuf::from(std::env::var("TMPDIR")?);
    let Some(fx) = Fx::new("n08", stub_dir.clone()).await? else {
        return Ok(());
    };

    // Preparation: individually legal files summing over 2 GiB are killed while still writing.
    set_quota_scenario(&stub_dir, Some("prepare"))?;
    let (prism_id, _, _) = fx.create_prism(90).await?;
    fx.reset_artifact_for_render(prism_id).await?;
    let started = std::time::Instant::now();
    let result = render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, prism_id, 1).await;
    assert_eq!(result.err(), Some("verify_failed"));
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "prepare overflow waited for child completion: {:?}",
        started.elapsed()
    );
    assert_scenario_teardown(&stub_dir, &tmp).await?;
    set_quota_scenario(&stub_dir, None)?;
    let (positive, _, _) = fx.create_prism(90).await?;
    fx.reset_artifact_for_render(positive).await?;
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, positive, 1).await,
        Ok(RenderOutcome::Rendered)
    );
    assert_no_render_roots(&tmp)?;

    // Normalization: sparse outputs exceed the aggregate quota during audio preparation.
    set_quota_scenario(&stub_dir, Some("normalize"))?;
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = seed_audio_export(&fx, prism_id, &manifest, &build).await?;
    let started = std::time::Instant::now();
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        Some(ExportOutcome::Failed)
    );
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "normalization overflow waited for child completion: {:?}",
        started.elapsed()
    );
    let row = fx
        .export(job)
        .await?
        .ok_or("normalize failure row missing")?;
    assert_eq!(row.error_reason.as_deref(), Some("verify_failed"));
    assert_scenario_teardown(&stub_dir, &tmp).await?;
    set_quota_scenario(&stub_dir, None)?;
    let (positive, manifest, build) = fx.create_prism(90).await?;
    let positive_job = seed_audio_export(&fx, positive, &manifest, &build).await?;
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        Some(ExportOutcome::Succeeded)
    );
    assert_eq!(
        fx.export(positive_job).await?.map(|row| row.status),
        Some("succeeded".to_owned())
    );
    assert_no_render_roots(&tmp)?;

    // Export: protective monitor kills the child while several legal files exceed the total.
    set_quota_scenario(&stub_dir, Some("export"))?;
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let started = std::time::Instant::now();
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        Some(ExportOutcome::Failed)
    );
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "export overflow waited for child completion: {:?}",
        started.elapsed()
    );
    let row = fx.export(job).await?.ok_or("export failure row missing")?;
    assert_eq!(row.error_reason.as_deref(), Some("verify_failed"));
    assert_scenario_teardown(&stub_dir, &tmp).await?;
    set_quota_scenario(&stub_dir, None)?;
    let (positive, manifest, build) = fx.create_prism(90).await?;
    let positive_job = fx
        .seed_export(
            positive, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        Some(ExportOutcome::Succeeded)
    );
    assert_eq!(
        fx.export(positive_job).await?.map(|row| row.status),
        Some("succeeded".to_owned())
    );
    assert_no_render_roots(&tmp)?;

    // Timeout teardown: the child is killed and its temporary root removed.
    set_quota_scenario(&stub_dir, Some("timeout"))?;
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let started = std::time::Instant::now();
    assert_eq!(
        process_next_motion_export(&fx.maint, &fx.store, fx.tenant).await?,
        Some(ExportOutcome::Failed)
    );
    assert!(
        started.elapsed() >= Duration::from_millis(900)
            && started.elapsed() < Duration::from_millis(2500),
        "timeout not bounded: {:?}",
        started.elapsed()
    );
    let row = fx.export(job).await?.ok_or("timeout row missing")?;
    assert_eq!(row.error_reason.as_deref(), Some("timeout"));
    let pid: u32 = std::fs::read_to_string(stub_dir.join("scenario_pid"))?
        .trim()
        .parse()?;
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "timeout child {pid} survived"
    );
    assert_no_render_roots(&tmp)?;

    // Cancellation teardown: a live child is killed and its temporary root removed.
    set_quota_scenario(&stub_dir, Some("cancel"))?;
    let (prism_id, manifest, build) = fx.create_prism(90).await?;
    let job = fx
        .seed_export(
            prism_id, &manifest, &build, "proof720", 90, "queued", 0, None,
        )
        .await?;
    let pool = fx.maint.clone();
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let handle =
        tokio::spawn(async move { process_next_motion_export(&pool, &store, tenant).await });
    for _ in 0..300 {
        if stub_dir.join("scenario_started").is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        stub_dir.join("scenario_started").is_file(),
        "cancel child never started"
    );
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "UPDATE prism_motion_exports \
             SET status = 'cancelled', cancel_requested = true, stage = NULL, \
                 lease_token = NULL, lease_expires_at = NULL, completed_at = now(), updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let outcome = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .map_err(|_| "cancel teardown timed out")???;
    assert_eq!(outcome, Some(ExportOutcome::Cancelled));
    let pid: u32 = std::fs::read_to_string(stub_dir.join("scenario_pid"))?
        .trim()
        .parse()?;
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "cancelled child {pid} survived"
    );
    assert_no_render_roots(&tmp)?;
    set_quota_scenario(&stub_dir, None)?;
    Ok(())
}

#[path = "motion_output_bound.rs"]
mod output_bound;
