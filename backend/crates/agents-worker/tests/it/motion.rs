//! Motion recovery sweep: pending/missing artifacts, stale claims, concurrent ticks and missing
//! comment placements, each with a negative control.

use std::path::{Path, PathBuf};

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_storage::ObjectStore;
use agents_worker::motion::{
    RenderOutcome, motion_tenants, render_motion_artifacts, sweep_motion_tenant,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{BoxError, enter_motion_enabled_test, motion_pilots_on, seed_tenant, test_urls};

const CHILD_FLAG: &str = "MOTION_SWEEP_TEST_CHILD";

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

fn scene() -> Value {
    json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "dot", "type": "shape", "name": "Dot", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [900, 500, 120, 120],
                "shape": "ellipse", "fill": "#ff8a00"
            }]
        }]
    })
}

fn child_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AGENTS_MOTION_RENDER_BIN").map(PathBuf::from) {
        return path.is_file().then_some(path);
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(8) {
            candidates.push(ancestor.join("agents-motion-render"));
            candidates.push(ancestor.join("deps").join("agents-motion-render"));
        }
    }
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        candidates.push(target.join("debug").join("agents-motion-render"));
    }
    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/debug/agents-motion-render"),
    );
    candidates.into_iter().find(|candidate| candidate.is_file())
}

/// Runs the current test as a child with renderer environment variables, or returns `true` when
/// this process is that child. The wrapper counts renderer invocations for the concurrency proof.
async fn enter_render_child(test_name: &str) -> Result<bool, BoxError> {
    if std::env::var(CHILD_FLAG).ok().as_deref() == Some(test_name) {
        return Ok(true);
    }
    if test_urls()?.is_none() {
        return Ok(false);
    }
    let Some(real_bin) = child_binary() else {
        eprintln!("skipped motion sweep render test: agents-motion-render not built");
        return Ok(false);
    };
    let dir = std::env::temp_dir().join(format!(
        "motion-sweep-render-{}-{}",
        Uuid::now_v7().simple(),
        std::process::id()
    ));
    std::fs::create_dir_all(&dir)?;
    let wrapper = dir.join("render-wrapper.sh");
    let count_file = dir.join("render-count");
    std::fs::write(
        &wrapper,
        "#!/bin/sh\nprintf 'x\\n' >> \"$MOTION_TEST_COUNT_FILE\"\nexec \"$MOTION_TEST_REAL_BIN\" \"$@\"\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))?;
    }
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env(CHILD_FLAG, test_name)
        .env("MOTION_RENDER_BIN", &wrapper)
        .env("MOTION_TEST_REAL_BIN", &real_bin)
        .env("MOTION_TEST_COUNT_FILE", &count_file)
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "30000");
    motion_pilots_on(&mut command);
    let output = command.output().await?;
    let status = output.status;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        status.success(),
        "motion sweep child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(false)
}

fn render_count() -> Result<usize, BoxError> {
    let path = std::env::var("MOTION_TEST_COUNT_FILE")?;
    Ok(std::fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.is_empty())
        .count())
}

#[derive(Debug, sqlx::FromRow)]
struct ArtifactRow {
    state: String,
    attempts: i32,
    poster_sha256: Option<String>,
    error_code: Option<String>,
    claimed_at: Option<DateTime<Utc>>,
    engine_fingerprint: String,
    build_key: Option<String>,
    font_manifest_hash: String,
    normalized_media_sha256: Option<String>,
    approved_at: Option<DateTime<Utc>>,
}

struct Fx {
    app: DbPool,
    maint: DbPool,
    tenant: TenantId,
    user: UserId,
    store: ObjectStore,
    storage_root: PathBuf,
}

impl Drop for Fx {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.storage_root);
    }
}

impl Fx {
    async fn new(suffix: &str) -> Result<Option<Self>, BoxError> {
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
        let storage_root =
            std::env::temp_dir().join(format!("motion-sweep-store-{}-{}", suffix, tenant));
        std::fs::create_dir_all(&storage_root)?;
        let store = ObjectStore::local(&storage_root);
        Ok(Some(Self {
            app,
            maint,
            tenant,
            user,
            store,
            storage_root,
        }))
    }

    async fn create_prism(&self, body: &Value) -> Result<(Uuid, String), BoxError> {
        let prism_id = Uuid::now_v7();
        let body_text = body.to_string();
        let content_sha = sha256_hex(body_text.as_bytes());
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'motion', 'Motion Recovery', 1, now(), now())",
        )
        .bind(prism_id)
        .bind(self.tenant.as_uuid())
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        Self::insert_version(&mut tx, self.tenant, prism_id, 1, &body_text, &content_sha).await?;
        tx.commit().await?;
        Ok((prism_id, content_sha))
    }

    async fn add_version(
        &self,
        prism_id: Uuid,
        version: i32,
        body: &Value,
    ) -> Result<String, BoxError> {
        let body_text = body.to_string();
        let content_sha = sha256_hex(body_text.as_bytes());
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        Self::insert_version(
            &mut tx,
            self.tenant,
            prism_id,
            version,
            &body_text,
            &content_sha,
        )
        .await?;
        sqlx::query(
            "UPDATE prisms SET latest_version = greatest(latest_version, $3), updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(content_sha)
    }

    async fn insert_version(
        tx: &mut agents_db::TenantTx<'_>,
        tenant: TenantId,
        prism_id: Uuid,
        version: i32,
        body_text: &str,
        content_sha: &str,
    ) -> Result<(), BoxError> {
        let manifest_key =
            format!("tenants/{tenant}/prisms/{prism_id}/versions/{version}/manifest.json");
        let lineage_json = if version > 1 {
            let previous: Option<String> = sqlx::query_scalar(
                "SELECT body_content FROM prism_versions \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
            )
            .bind(tenant.as_uuid())
            .bind(prism_id)
            .bind(version - 1)
            .fetch_optional(tx.conn())
            .await?;
            previous.and_then(|previous_body| {
                agents_prism::derive_lineage_json(
                    version - 1,
                    version,
                    &previous_body,
                    body_text,
                    &[],
                )
            })
        } else {
            None
        };
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
                design_snapshot_json, entry_file, language, saved_by_person, validation_status, origin, \
                lineage_json) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 'motion.json', 'json', true, 'pending', 'person', $8)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(manifest_key)
        .bind(content_sha)
        .bind(body_text)
        .bind(&lineage_json)
        .execute(tx.conn())
        .await?;
        Ok(())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one parameter per artifact column under test"
    )]
    async fn seed_artifact(
        &self,
        prism_id: Uuid,
        version: i32,
        source_sha: &str,
        state: &str,
        attempts: i32,
        claimed_at: Option<DateTime<Utc>>,
        updated_at: DateTime<Utc>,
    ) -> Result<(), BoxError> {
        let poster_sha = (state == "ready").then(|| "a".repeat(64));
        let poster_width = poster_sha.as_ref().map(|_| 1280_i32);
        let poster_height = poster_sha.as_ref().map(|_| 720_i32);
        let build_key = poster_sha.as_ref().map(|_| "seed-build".to_owned());
        let error_code = match state {
            "failed" => Some("internal"),
            "unavailable" => Some("sandbox_unavailable"),
            _ => None,
        };
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "INSERT INTO prism_motion_artifacts \
               (tenant_id, prism_id, version, state, source_sha256, build_key, poster_sha256, \
                poster_width, poster_height, engine_fingerprint, error_code, attempts, claimed_at, \
                created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, now(), $14)",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(state)
        .bind(source_sha)
        .bind(build_key)
        .bind(poster_sha)
        .bind(poster_width)
        .bind(poster_height)
        .bind(agents_motion::ENGINE_FINGERPRINT)
        .bind(error_code)
        .bind(attempts)
        .bind(claimed_at)
        .bind(updated_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn artifact(
        &self,
        prism_id: Uuid,
        version: i32,
    ) -> Result<Option<ArtifactRow>, BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT state, attempts, poster_sha256, error_code, claimed_at, \
                    engine_fingerprint, build_key, font_manifest_hash, \
                    normalized_media_sha256, approved_at \
             FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn set_engine(
        &self,
        prism_id: Uuid,
        version: i32,
        fingerprint: &str,
    ) -> Result<(), BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts SET engine_fingerprint = $4 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(fingerprint)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn insert_comment(
        &self,
        prism_id: Uuid,
        version: i32,
        anchor: &Value,
    ) -> Result<Uuid, BoxError> {
        let root_id = Uuid::now_v7();
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prism_comments \
               (id, tenant_id, prism_id, version, author_user_id, author_label, anchor_kind, \
                anchor_json, body, status) \
             VALUES ($1, $2, $3, $4, $5, 'Reviewer', 'motion', $6, 'keep it upright', 'open')",
        )
        .bind(root_id)
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(version)
        .bind(self.user.as_uuid())
        .bind(anchor)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(root_id)
    }

    async fn placement(
        &self,
        prism_id: Uuid,
        root_id: Uuid,
        version: i32,
    ) -> Result<Option<(String, i32)>, BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT mapping_state, placement_revision FROM prism_comment_placements \
             WHERE tenant_id = $1 AND prism_id = $2 AND root_id = $3 AND version = $4",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(root_id)
        .bind(version)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }
}

#[tokio::test]
async fn motion_sweep_renders_pending_and_missing_artifacts() -> Result<(), BoxError> {
    const NAME: &str = "motion_sweep_renders_pending_and_missing_artifacts";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("pending").await? else {
        return Ok(());
    };
    let body = scene();
    let (prism_id, _sha1) = fx.create_prism(&body).await?;
    let sha2 = fx.add_version(prism_id, 2, &body).await?;
    // v1 has no artifact row; v2 was left `pending` after a crash between commit and render.
    fx.seed_artifact(prism_id, 2, &sha2, "pending", 0, None, Utc::now())
        .await?;
    // Renderer recovery requeues `unavailable` for the same digest and engine.
    let (unavailable_prism, unavailable_sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(
        unavailable_prism,
        1,
        &unavailable_sha,
        "unavailable",
        1,
        Some(Utc::now()),
        Utc::now(),
    )
    .await?;

    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 3, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    for version in [1_i32, 2_i32] {
        let row = fx
            .artifact(prism_id, version)
            .await?
            .ok_or("artifact row missing after sweep")?;
        assert_eq!(row.state, "ready");
        assert_eq!(row.attempts, 1);
        assert_eq!(row.error_code, None);
        assert!(row.poster_sha256.is_some());
    }
    let recovered = fx
        .artifact(unavailable_prism, 1)
        .await?
        .ok_or("unavailable artifact row vanished")?;
    assert_eq!(recovered.state, "ready");
    assert_eq!(recovered.attempts, 2);
    assert!(recovered.poster_sha256.is_some());
    assert_eq!(render_count()?, 3, "one renderer run per recovered version");

    // The next tick has nothing left to recover.
    let again = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(again.rendered, 0, "{again:?}");
    assert_eq!(render_count()?, 3);
    Ok(())
}

#[tokio::test]
async fn motion_sweep_reclaims_stale_rendering_claim_only() -> Result<(), BoxError> {
    const NAME: &str = "motion_sweep_reclaims_stale_rendering_claim_only";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("stale").await? else {
        return Ok(());
    };
    let body = scene();
    let (stale_prism, stale_sha) = fx.create_prism(&body).await?;
    let stale_at = Utc::now() - Duration::minutes(15);
    fx.seed_artifact(
        stale_prism,
        1,
        &stale_sha,
        "rendering",
        1,
        Some(stale_at),
        stale_at,
    )
    .await?;
    let (fresh_prism, fresh_sha) = fx.create_prism(&body).await?;
    let fresh_at = Utc::now();
    fx.seed_artifact(
        fresh_prism,
        1,
        &fresh_sha,
        "rendering",
        1,
        Some(fresh_at),
        fresh_at,
    )
    .await?;

    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 1, "{report:?}");
    let reclaimed = fx
        .artifact(stale_prism, 1)
        .await?
        .ok_or("stale artifact row missing")?;
    assert_eq!(reclaimed.state, "ready");
    assert_eq!(reclaimed.attempts, 2);
    let live = fx
        .artifact(fresh_prism, 1)
        .await?
        .ok_or("fresh artifact row missing")?;
    assert_eq!(live.state, "rendering");
    assert_eq!(live.attempts, 1);
    assert_eq!(
        live.claimed_at.map(|at| at.timestamp_millis()),
        Some(fresh_at.timestamp_millis()),
        "the live claim's timestamp must be untouched"
    );
    assert_eq!(render_count()?, 1, "the live claim must not render again");
    Ok(())
}

#[tokio::test]
async fn motion_sweep_concurrent_ticks_render_once() -> Result<(), BoxError> {
    const NAME: &str = "motion_sweep_concurrent_ticks_render_once";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("concurrent").await? else {
        return Ok(());
    };
    let body = scene();
    let (prism_id, sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(prism_id, 1, &sha, "pending", 0, None, Utc::now())
        .await?;

    let (first, second) = tokio::join!(
        sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50),
        sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50),
    );
    let first = first?;
    let second = second?;
    assert_eq!(
        first.rendered + second.rendered,
        1,
        "two concurrent ticks rendered more than once: {first:?} {second:?}"
    );
    assert_eq!(first.failed + second.failed, 0, "{first:?} {second:?}");
    let row = fx
        .artifact(prism_id, 1)
        .await?
        .ok_or("artifact row missing after concurrent sweep")?;
    assert_eq!(row.state, "ready");
    assert_eq!(row.attempts, 1, "claim was taken twice");
    assert_eq!(render_count()?, 1, "renderer ran more than once");
    Ok(())
}

#[tokio::test]
async fn motion_sweep_retries_failed_and_changed_config_respects_limits() -> Result<(), BoxError> {
    const NAME: &str = "motion_sweep_retries_failed_and_changed_config_respects_limits";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("failed").await? else {
        return Ok(());
    };
    let body = scene();
    let old = Utc::now() - Duration::minutes(10);
    let (retry_prism, retry_sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(retry_prism, 1, &retry_sha, "failed", 1, Some(old), old)
        .await?;
    let (fresh_prism, fresh_sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(
        fresh_prism,
        1,
        &fresh_sha,
        "failed",
        1,
        Some(Utc::now()),
        Utc::now(),
    )
    .await?;
    let (capped_prism, capped_sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(capped_prism, 1, &capped_sha, "failed", 3, Some(old), old)
        .await?;
    let (unavailable_prism, unavailable_sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(
        unavailable_prism,
        1,
        &unavailable_sha,
        "unavailable",
        1,
        Some(old),
        old,
    )
    .await?;
    // A fingerprint mismatch never replaces an approved artifact; unavailable rows still retry
    // for their saved digest and engine identity.
    let (ready_old_prism, ready_old_sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(ready_old_prism, 1, &ready_old_sha, "ready", 1, None, old)
        .await?;
    fx.set_engine(ready_old_prism, 1, "motion-engine/old")
        .await?;
    let (unavailable_old_prism, unavailable_old_sha) = fx.create_prism(&body).await?;
    fx.seed_artifact(
        unavailable_old_prism,
        1,
        &unavailable_old_sha,
        "unavailable",
        1,
        Some(old),
        old,
    )
    .await?;
    fx.set_engine(unavailable_old_prism, 1, "motion-engine/old")
        .await?;
    let old_ready_poster = fx
        .artifact(ready_old_prism, 1)
        .await?
        .and_then(|row| row.poster_sha256);

    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 2, "{report:?}");
    assert_eq!(report.failed, 1, "{report:?}");
    let recovered = fx
        .artifact(retry_prism, 1)
        .await?
        .ok_or("recovered artifact row missing")?;
    assert_eq!(recovered.state, "ready");
    assert_eq!(recovered.attempts, 2);
    assert!(recovered.poster_sha256.is_some());
    let recovered_unavailable = fx
        .artifact(unavailable_prism, 1)
        .await?
        .ok_or("recovered unavailable artifact row missing")?;
    assert_eq!(recovered_unavailable.state, "ready");
    assert_eq!(recovered_unavailable.attempts, 2);
    assert!(recovered_unavailable.poster_sha256.is_some());
    for (prism_id, expected_state, expected_attempts) in [
        (fresh_prism, "failed", 1),
        (capped_prism, "failed", 3),
        (ready_old_prism, "ready", 1),
        (unavailable_old_prism, "unavailable", 2),
    ] {
        let row = fx
            .artifact(prism_id, 1)
            .await?
            .ok_or("negative-control artifact row missing")?;
        assert_eq!(row.state, expected_state);
        assert_eq!(row.attempts, expected_attempts);
    }
    let preserved = fx
        .artifact(ready_old_prism, 1)
        .await?
        .ok_or("ready old artifact missing")?;
    assert_eq!(preserved.engine_fingerprint, "motion-engine/old");
    assert_eq!(preserved.poster_sha256, old_ready_poster);
    let requeued_old = fx
        .artifact(unavailable_old_prism, 1)
        .await?
        .ok_or("requeued old artifact missing")?;
    assert_eq!(requeued_old.engine_fingerprint, "motion-engine/old");
    assert_eq!(requeued_old.attempts, 2);
    assert_eq!(render_count()?, 2);
    Ok(())
}

#[tokio::test]
async fn motion_sweep_persists_cut_build_identity_and_replays_or_rolls_back() -> Result<(), BoxError>
{
    const NAME: &str = "motion_sweep_persists_cut_build_identity_and_replays_or_rolls_back";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("identity").await? else {
        return Ok(());
    };
    let body = scene();
    let (prism_id, sha1) = fx.create_prism(&body).await?;
    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 1, "{report:?}");
    let first = fx
        .artifact(prism_id, 1)
        .await?
        .ok_or("first artifact missing")?;
    assert_eq!(first.state, "ready");
    assert_eq!(first.engine_fingerprint, agents_motion::ENGINE_FINGERPRINT);
    assert_eq!(
        first.font_manifest_hash,
        agents_motion::font_manifest_hash()
    );
    assert!(
        first.approved_at.is_some(),
        "cut build identity must be approved"
    );
    let media = first
        .normalized_media_sha256
        .clone()
        .ok_or("normalized media identity missing")?;
    assert_eq!(media.len(), 64);
    let typed = agents_motion::validate_scene(
        body.to_string().as_bytes(),
        agents_motion::ValidateOptions { max_schema: 2 },
    )?;
    let expected_build = agents_prism::scene_build_key(
        &typed,
        body.to_string().as_bytes(),
        &Default::default(),
        None,
    );
    assert_eq!(first.build_key.as_deref(), Some(expected_build.as_str()));

    // Replay uses the saved identity and does not invoke the renderer again.
    let replay = render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, prism_id, 1).await?;
    assert_eq!(replay, RenderOutcome::Skipped);
    assert_eq!(render_count()?, 1);

    // A newer engine row (N+1) and an older one (N) coexist without replacing each other.
    let sha2 = fx.add_version(prism_id, 2, &body).await?;
    fx.seed_artifact(prism_id, 2, &sha2, "ready", 1, None, Utc::now())
        .await?;
    fx.set_engine(prism_id, 2, "motion-engine/2").await?;
    // Rollback view: the current binary is N (motion-engine/1); both saved rows stay untouched.
    let sweep = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(sweep.rendered, 0, "{sweep:?}");
    assert_eq!(render_count()?, 1);
    let old = fx
        .artifact(prism_id, 1)
        .await?
        .ok_or("old artifact missing")?;
    assert_eq!(old.engine_fingerprint, agents_motion::ENGINE_FINGERPRINT);
    assert_eq!(old.poster_sha256, first.poster_sha256);
    assert_eq!(old.normalized_media_sha256, first.normalized_media_sha256);
    assert_eq!(old.approved_at, first.approved_at);
    let newer = fx
        .artifact(prism_id, 2)
        .await?
        .ok_or("newer artifact missing")?;
    assert_eq!(newer.engine_fingerprint, "motion-engine/2");
    assert_eq!(newer.attempts, 1);
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, prism_id, 2).await?,
        RenderOutcome::Skipped
    );
    assert_eq!(render_count()?, 1);
    let _ = sha1;
    Ok(())
}

#[tokio::test]
async fn motion_sweep_maps_missing_comment_placements() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("mapping").await? else {
        return Ok(());
    };
    let body = scene();
    let (prism_id, sha1) = fx.create_prism(&body).await?;
    let sha2 = fx.add_version(prism_id, 2, &body).await?;
    // Artifacts are already ready, so this tick only has placement work.
    fx.seed_artifact(prism_id, 1, &sha1, "ready", 1, None, Utc::now())
        .await?;
    fx.seed_artifact(prism_id, 2, &sha2, "ready", 1, None, Utc::now())
        .await?;
    let anchor = json!({
        "schema": 1,
        "sceneId": "reveal",
        "startFrame": 0,
        "endFrameExclusive": 1,
        "referenceFrame": 0,
        "sceneOffsetFrames": 0,
        "fps": 30,
        "target": {"type": "frame"}
    });
    let root_id = fx.insert_comment(prism_id, 1, &anchor).await?;
    assert_eq!(fx.placement(prism_id, root_id, 2).await?, None);

    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.mapped, 1, "{report:?}");
    assert_eq!(report.rendered, 0, "{report:?}");
    let placement = fx
        .placement(prism_id, root_id, 2)
        .await?
        .ok_or("missing placement was not mapped")?;
    assert_eq!(placement, ("exact".to_owned(), 1));

    // A second tick is idempotent and keeps the existing placement revision.
    let again = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(again.mapped, 0, "{again:?}");
    assert_eq!(
        fx.placement(prism_id, root_id, 2).await?,
        Some(("exact".to_owned(), 1))
    );
    Ok(())
}

#[tokio::test]
async fn motion_mapping_sweep_runs_without_storage_argument() -> Result<(), BoxError> {
    let Some(fx) = Fx::new("mapping-no-store").await? else {
        return Ok(());
    };
    let body = scene();
    let (prism_id, sha1) = fx.create_prism(&body).await?;
    let sha2 = fx.add_version(prism_id, 2, &body).await?;
    let now = Utc::now();
    fx.seed_artifact(prism_id, 1, &sha1, "ready", 1, None, now)
        .await?;
    fx.seed_artifact(prism_id, 2, &sha2, "ready", 1, None, now)
        .await?;
    let root_id = fx
        .insert_comment(
            prism_id,
            1,
            &json!({
                "schema": 1,
                "sceneId": "reveal",
                "startFrame": 0,
                "endFrameExclusive": 1,
                "referenceFrame": 0,
                "sceneOffsetFrames": 0,
                "fps": 30,
                "target": {"type": "frame"}
            }),
        )
        .await?;
    let report =
        agents_worker::motion::sweep_motion_mapping_tenant(&fx.maint, fx.tenant, 50).await?;
    assert_eq!(report.mapped, 1, "{report:?}");
    assert_eq!(
        fx.placement(prism_id, root_id, 2).await?,
        Some(("exact".to_owned(), 1))
    );
    Ok(())
}

#[tokio::test]
async fn motion_sweep_due_tenants_only_returns_tenants_with_due_work() -> Result<(), BoxError> {
    let Some(due_artifact) = Fx::new("due-artifact").await? else {
        return Ok(());
    };
    let Some(due_mapping) = Fx::new("due-mapping").await? else {
        return Ok(());
    };
    let Some(live) = Fx::new("due-live").await? else {
        return Ok(());
    };
    let Some(idle) = Fx::new("due-idle").await? else {
        return Ok(());
    };
    let body = scene();
    let old = Utc::now() - Duration::minutes(15);

    // Stale rendering claim: due through the stale-lease branch.
    let (stale_prism, stale_sha) = due_artifact.create_prism(&body).await?;
    due_artifact
        .seed_artifact(stale_prism, 1, &stale_sha, "rendering", 1, Some(old), old)
        .await?;

    // Open motion comment on v1 with no placement on v2: due through the mapping branch.
    let (mapping_prism, sha1) = due_mapping.create_prism(&body).await?;
    let sha2 = due_mapping.add_version(mapping_prism, 2, &body).await?;
    let now = Utc::now();
    due_mapping
        .seed_artifact(mapping_prism, 1, &sha1, "ready", 1, None, now)
        .await?;
    due_mapping
        .seed_artifact(mapping_prism, 2, &sha2, "ready", 1, None, now)
        .await?;
    due_mapping
        .insert_comment(
            mapping_prism,
            1,
            &json!({
                "schema": 1,
                "sceneId": "reveal",
                "startFrame": 0,
                "endFrameExclusive": 1,
                "referenceFrame": 0,
                "sceneOffsetFrames": 0,
                "fps": 30,
                "target": {"type": "frame"}
            }),
        )
        .await?;

    // A live rendering lease and a tenant with no work are not due.
    let (live_prism, live_sha) = live.create_prism(&body).await?;
    live.seed_artifact(live_prism, 1, &live_sha, "rendering", 1, Some(now), now)
        .await?;

    let tenants = motion_tenants(&due_artifact.maint).await?;
    assert!(
        tenants.contains(&due_artifact.tenant),
        "stale artifact tenant missing: {tenants:?}"
    );
    assert!(
        tenants.contains(&due_mapping.tenant),
        "missing placement tenant missing: {tenants:?}"
    );
    assert!(
        !tenants.contains(&live.tenant),
        "live lease tenant was returned: {tenants:?}"
    );
    assert!(
        !tenants.contains(&idle.tenant),
        "idle tenant was returned: {tenants:?}"
    );
    Ok(())
}

#[tokio::test]
async fn maintenance_due_scan_cannot_read_other_tenant_content() -> Result<(), BoxError> {
    let Some(owner) = Fx::new("rls-owner").await? else {
        return Ok(());
    };
    let Some(other) = Fx::new("rls-other").await? else {
        return Ok(());
    };
    let body = scene();
    let (prism_id, _sha) = owner.create_prism(&body).await?;
    let root_id = owner
        .insert_comment(
            prism_id,
            1,
            &json!({
                "schema": 1,
                "sceneId": "reveal",
                "startFrame": 0,
                "endFrameExclusive": 1,
                "referenceFrame": 0,
                "sceneOffsetFrames": 0,
                "fps": 30,
                "target": {"type": "frame"}
            }),
        )
        .await?;

    let version_body: Option<String> = sqlx::query_scalar(
        "SELECT body_content FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
    )
    .bind(owner.tenant.as_uuid())
    .bind(prism_id)
    .fetch_optional(other.maint.raw_pool())
    .await?;
    assert_eq!(
        version_body, None,
        "maintenance read another tenant's scene body outside a tenant transaction"
    );
    let comment_body: Option<String> =
        sqlx::query_scalar("SELECT body FROM prism_comments WHERE tenant_id = $1 AND id = $2")
            .bind(owner.tenant.as_uuid())
            .bind(root_id)
            .fetch_optional(other.maint.raw_pool())
            .await?;
    assert_eq!(
        comment_body, None,
        "maintenance read another tenant's comment outside a tenant transaction"
    );

    // Positive control: the same reads work once the transaction is scoped to the owning tenant.
    let mut tx = other.maint.begin_tenant(owner.tenant, None).await?;
    let readable_version: Option<String> = sqlx::query_scalar(
        "SELECT body_content FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
    )
    .bind(owner.tenant.as_uuid())
    .bind(prism_id)
    .fetch_optional(tx.conn())
    .await?;
    let readable_comment: Option<String> =
        sqlx::query_scalar("SELECT body FROM prism_comments WHERE tenant_id = $1 AND id = $2")
            .bind(owner.tenant.as_uuid())
            .bind(root_id)
            .fetch_optional(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(readable_version.as_deref(), Some(body.to_string().as_str()));
    assert_eq!(readable_comment.as_deref(), Some("keep it upright"));
    Ok(())
}
