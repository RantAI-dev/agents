//! N09 worker proofs: immutable saved identity, unavailable/missing-image bounds and retained engines.

use std::collections::BTreeMap;
use std::path::PathBuf;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_prism::{motion_build_key, motion_design_revision, motion_media_manifest_sha256};
use agents_storage::ObjectStore;
use agents_worker::motion::{
    FrozenMotionFile, IDENTITY_UNAVAILABLE_CODE, RenderOutcome, persist_motion_version_identity,
    render_motion_artifacts, resolve_motion_version_identity, store_version_file_grants,
    sweep_motion_tenant,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{BoxError, seed_tenant, test_urls};

const SOURCE_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0,
    0, 0, 114, 182, 13, 36, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 132,
    25, 96, 12, 0, 71, 202, 7, 249, 103, 89, 110, 183, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
    130,
];
const ASSET_ID: Uuid = Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0001);
const RETIRED_ENGINE: &str = "motion-engine/retired-n";
const ROLLBACK_ENGINE: &str = "motion-engine/rollback-n";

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

fn asset_scene() -> (Value, String) {
    let hash = format!("sha256:{}", sha256_hex(SOURCE_PNG));
    let body = json!({
        "schema": 1, "width": 1920, "height": 1080, "fps": 30,
        "durationFrames": 90, "background": "#ffd382", "seed": 819,
        "assets": [{
            "id": "pack", "fileId": ASSET_ID.to_string(), "hash": hash,
            "mime": "image/png", "bytes": SOURCE_PNG.len(), "width": 2, "height": 2
        }],
        "scenes": [{
            "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 90,
            "layers": [{
                "id": "photo", "type": "image", "name": "Photo", "z": 1,
                "inFrame": 0, "outFrameExclusive": 90, "box": [200, 100, 400, 400],
                "asset": "pack"
            }]
        }]
    });
    (body, hash)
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
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/debug/agents-motion-render"),
    );
    candidates.into_iter().find(|candidate| candidate.is_file())
}

fn executable(path: &std::path::Path, content: &str) -> Result<(), BoxError> {
    std::fs::write(path, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(())
}

async fn enter_child(test_name: &str, mode: &str) -> Result<bool, BoxError> {
    if std::env::var("MOTION_IDENTITY_CHILD").ok().as_deref() == Some(test_name) {
        return Ok(true);
    }
    if test_urls()?.is_none() {
        return Ok(false);
    }
    let Some(real_bin) = child_binary() else {
        eprintln!("skipped motion identity render test: agents-motion-render not built");
        return Ok(false);
    };
    let dir = std::env::temp_dir().join(format!(
        "motion-identity-{}-{}",
        Uuid::now_v7().simple(),
        std::process::id()
    ));
    std::fs::create_dir_all(&dir)?;
    let count = dir.join("count");
    let wrapper = dir.join("wrapper.sh");
    executable(
        &wrapper,
        "#!/bin/sh\nprintf 'x\\n' >> \"$MOTION_TEST_COUNT_FILE\"\nexec \"$MOTION_TEST_REAL_BIN\" \"$@\"\n",
    )?;
    let ffmpeg = dir.join("ffmpeg.sh");
    executable(
        &ffmpeg,
        "#!/bin/sh\nprev=''; src=''; last=''\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"-i\" ]; then src=\"$a\"; fi\n  prev=\"$a\"; last=\"$a\"\ndone\ncp \"$src\" \"$last\"\n",
    )?;
    let docker = dir.join("docker.sh");
    executable(
        &docker,
        r#"#!/bin/sh
set -u
[ -e "$MOTION_TEST_DOCKER_GATE" ] || exit 125
printf '%s\n' "$*" >> "$MOTION_TEST_DOCKER_LOG"
in=''
prev=''
for a in "$@"; do
  if [ "$prev" = "-v" ]; then
    case "$a" in
      *:/in:ro) in="${a%:/in:ro}" ;;
    esac
  fi
  prev="$a"
done
[ -n "$in" ] || exit 125
out=$(mktemp -d "${TMPDIR:-/tmp}/motion-identity-out.XXXXXX") || exit 125
chmod 700 "$out"
MOTION_RENDER_IN="$in" MOTION_RENDER_OUT="$out" MOTION_RENDER_STDOUT_TRANSFER=1 "$MOTION_TEST_REAL_BIN"
status=$?
rm -rf "$out"
exit $status
"#,
    )?;
    let mut command = tokio::process::Command::new(std::env::current_exe()?);
    command
        .args([test_name, "--nocapture"])
        .env("MOTION_IDENTITY_CHILD", test_name)
        .env("MOTION_TEST_REAL_BIN", &real_bin)
        .env("MOTION_TEST_COUNT_FILE", &count)
        .env("MOTION_TEST_DOCKER_LOG", dir.join("docker.log"))
        .env("MOTION_TEST_DOCKER_GATE", dir.join("docker.gate"))
        .env("MOTION_RENDER_SKIP_SELFTEST", "1")
        .env("MOTION_RENDER_TIMEOUT_MS", "30000");
    match mode {
        "direct" => {
            command.env("MOTION_RENDER_BIN", &wrapper);
        }
        "ffmpeg" => {
            command
                .env("MOTION_RENDER_BIN", &wrapper)
                .env("MOTION_RENDER_FFMPEG", &ffmpeg);
        }
        "map" => {
            let map = format!(
                r#"{{"{RETIRED_ENGINE}":"repo/render@sha256:{}","{}":"repo/render@sha256:{}"}}"#,
                "a".repeat(64),
                agents_motion::ENGINE_FINGERPRINT,
                "b".repeat(64)
            );
            command
                .env("RANTAI_SANDBOX_DOCKER_BIN", &docker)
                .env("MOTION_RENDER_IMAGES", map);
        }
        other => return Err(format!("unknown mode {other}").into()),
    }
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        output.status.success(),
        "motion identity child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(false)
}

fn invocation_count() -> usize {
    std::env::var("MOTION_TEST_COUNT_FILE")
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map_or(0, |text| {
            text.lines().filter(|line| !line.is_empty()).count()
        })
}

fn docker_calls() -> Vec<String> {
    std::env::var("MOTION_TEST_DOCKER_LOG")
        .ok()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|text| text.lines().map(ToOwned::to_owned).collect())
        .unwrap_or_default()
}

#[derive(Debug, sqlx::FromRow)]
struct ArtifactRow {
    state: String,
    attempts: i32,
    poster_sha256: Option<String>,
    error_code: Option<String>,
    engine_fingerprint: String,
    build_key: Option<String>,
    font_manifest_hash: String,
    normalized_media_sha256: Option<String>,
    design_revision: String,
    approved_at: Option<DateTime<Utc>>,
    recovery_key: String,
    recovery_generation: i32,
    updated_at: DateTime<Utc>,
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
            std::env::temp_dir().join(format!("motion-identity-store-{suffix}-{tenant}"));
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

    async fn create_prism(&self, body: &Value, engine: &str) -> Result<(Uuid, String), BoxError> {
        let prism_id = Uuid::now_v7();
        let body_text = body.to_string();
        let content_sha = sha256_hex(body_text.as_bytes());
        let mut tx = self.app.begin_tenant(self.tenant, Some(self.user)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'motion', 'Identity', 1, now(), now())",
        )
        .bind(prism_id)
        .bind(self.tenant.as_uuid())
        .bind(self.user.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, body_content, \
                design_snapshot_json, entry_file, language, saved_by_person, validation_status, origin) \
             VALUES ($1, $2, $3, 1, $4, $5, $6, NULL, 'motion.json', 'json', true, 'ok', 'person')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(format!(
            "tenants/{}/prisms/{prism_id}/versions/1/manifest.json",
            self.tenant
        ))
        .bind(&content_sha)
        .bind(&body_text)
        .execute(tx.conn())
        .await?;
        persist_motion_version_identity(
            tx.conn(),
            self.tenant.as_uuid(),
            prism_id,
            1,
            &content_sha,
            None,
        )
        .await?;
        if engine != agents_motion::ENGINE_FINGERPRINT {
            sqlx::query(
                "UPDATE prism_motion_artifacts SET engine_fingerprint = $4 \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            )
            .bind(self.tenant.as_uuid())
            .bind(prism_id)
            .bind(1)
            .bind(engine)
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
        Ok((prism_id, content_sha))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "test fixture writes one artifact identity row"
    )]
    async fn seed_artifact(
        &self,
        prism_id: Uuid,
        source_sha: &str,
        state: &str,
        engine: &str,
        font: &str,
        design: &str,
        build_key: Option<&str>,
        poster: Option<&str>,
        attempts: i32,
        updated_at: DateTime<Utc>,
    ) -> Result<(), BoxError> {
        let empty = BTreeMap::new();
        let media = motion_media_manifest_sha256(&empty);
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "INSERT INTO prism_motion_artifacts \
               (tenant_id, prism_id, version, state, source_sha256, engine_fingerprint, \
                font_manifest_hash, normalized_media_sha256, design_revision, build_key, \
                poster_sha256, poster_width, poster_height, error_code, attempts, claimed_at, \
                created_at, updated_at) \
             VALUES ($1, $2, 1, $3, $4, $5, $6, $7, $8, $9, $10, \
                     CASE WHEN $10 IS NULL THEN NULL ELSE 1280 END, \
                     CASE WHEN $10 IS NULL THEN NULL ELSE 720 END, NULL, $11, $12, now(), $12) \
             ON CONFLICT (tenant_id, prism_id, version) DO UPDATE SET \
               state = EXCLUDED.state, source_sha256 = EXCLUDED.source_sha256, \
               engine_fingerprint = EXCLUDED.engine_fingerprint, \
               font_manifest_hash = EXCLUDED.font_manifest_hash, \
               normalized_media_sha256 = EXCLUDED.normalized_media_sha256, \
               design_revision = EXCLUDED.design_revision, build_key = EXCLUDED.build_key, \
               poster_sha256 = EXCLUDED.poster_sha256, poster_width = EXCLUDED.poster_width, \
               poster_height = EXCLUDED.poster_height, error_code = NULL, \
               attempts = EXCLUDED.attempts, claimed_at = EXCLUDED.claimed_at, \
               updated_at = EXCLUDED.updated_at",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(state)
        .bind(source_sha)
        .bind(engine)
        .bind(font)
        .bind(&media)
        .bind(design)
        .bind(build_key)
        .bind(poster)
        .bind(attempts)
        .bind(updated_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn artifact(&self, prism_id: Uuid) -> Result<Option<ArtifactRow>, BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        let row = sqlx::query_as(
            "SELECT state, attempts, poster_sha256, error_code, engine_fingerprint, build_key, \
                    font_manifest_hash, normalized_media_sha256, design_revision, approved_at, \
                    recovery_key, recovery_generation, updated_at \
             FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .fetch_optional(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    async fn set_updated_at(&self, prism_id: Uuid, at: DateTime<Utc>) -> Result<(), BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts SET updated_at = $3 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn identity(
        &self,
        prism_id: Uuid,
    ) -> Result<Option<agents_worker::motion::MotionVersionIdentity>, BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        let value =
            resolve_motion_version_identity(tx.conn(), self.tenant.as_uuid(), prism_id, 1, true)
                .await?;
        tx.commit().await?;
        Ok(value)
    }
}

fn empty_build(body: &Value, engine: &str) -> Result<String, BoxError> {
    let typed = agents_motion::validate_scene(
        body.to_string().as_bytes(),
        agents_motion::ValidateOptions { max_schema: 2 },
    )?;
    Ok(motion_build_key(
        body.to_string().as_bytes(),
        &typed.assets,
        &BTreeMap::new(),
        &agents_motion::font_manifest_hash(),
        &motion_design_revision(None),
        engine,
    ))
}

#[tokio::test]
async fn unavailable_cut_never_uses_running_build_and_bounds_retries() -> Result<(), BoxError> {
    const NAME: &str = "unavailable_cut_never_uses_running_build_and_bounds_retries";
    if !enter_child(NAME, "direct").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-bounds").await? else {
        return Ok(());
    };
    let body = scene();
    let font = agents_motion::font_manifest_hash();
    let (retired, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let retired_row = fx.artifact(retired).await?.ok_or("retired row missing")?;
    assert_eq!(retired_row.state, "pending");
    assert_eq!(retired_row.font_manifest_hash, font);
    assert_eq!(retired_row.design_revision, motion_design_revision(None));
    assert_eq!(retired_row.engine_fingerprint, RETIRED_ENGINE);

    let (control, _) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 1, "{report:?}");
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(
        invocation_count(),
        1,
        "retired build must not invoke current renderer"
    );
    let blocked = fx.artifact(retired).await?.ok_or("blocked row missing")?;
    assert_eq!(blocked.state, "unavailable");
    assert_eq!(blocked.attempts, 1);
    assert_eq!(blocked.engine_fingerprint, RETIRED_ENGINE);
    assert_eq!(blocked.error_code.as_deref(), Some("sandbox_unavailable"));
    assert_eq!(blocked.build_key, None);
    assert_eq!(blocked.poster_sha256, None);
    let ok = fx.artifact(control).await?.ok_or("control row missing")?;
    assert_eq!(ok.state, "ready");
    assert_eq!(ok.engine_fingerprint, agents_motion::ENGINE_FINGERPRINT);
    assert_eq!(ok.font_manifest_hash, font);
    assert_eq!(ok.design_revision, motion_design_revision(None));
    assert!(ok.normalized_media_sha256.is_some());
    assert!(ok.approved_at.is_some());
    assert_eq!(
        ok.build_key.as_deref(),
        Some(empty_build(&body, agents_motion::ENGINE_FINGERPRINT)?.as_str())
    );

    // Immediate retry is held by backoff; elapsed backoff retries until the attempt cap.
    let again = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(again.rendered + again.failed, 0, "{again:?}");
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, retired, 1).await?,
        RenderOutcome::Skipped
    );
    assert_eq!(fx.artifact(retired).await?.map(|r| r.attempts), Some(1));
    for expected in [2_i32, 3_i32] {
        fx.set_updated_at(retired, Utc::now() - Duration::minutes(10))
            .await?;
        let _ = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
        let row = fx.artifact(retired).await?.ok_or("retry row missing")?;
        assert_eq!(row.state, "unavailable");
        assert_eq!(row.attempts, expected);
        assert_eq!(row.engine_fingerprint, RETIRED_ENGINE);
    }
    fx.set_updated_at(retired, Utc::now() - Duration::minutes(10))
        .await?;
    let _ = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(fx.artifact(retired).await?.map(|r| r.attempts), Some(3));
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, retired, 1).await?,
        RenderOutcome::Skipped
    );
    assert_eq!(fx.artifact(retired).await?.map(|r| r.attempts), Some(3));
    assert_eq!(invocation_count(), 1);
    assert_eq!(
        fx.identity(retired)
            .await?
            .map(|identity| (identity.state, identity.build_key)),
        Some(("unavailable".to_owned(), None))
    );

    // A retired cut that already had a proof keeps that last proof across a failed retry.
    let (proof_carrier, proof_sha) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let retired_build = empty_build(&body, RETIRED_ENGINE)?;
    let preserved_poster = "9".repeat(64);
    fx.seed_artifact(
        proof_carrier,
        &proof_sha,
        "unavailable",
        RETIRED_ENGINE,
        &font,
        &motion_design_revision(None),
        Some(&retired_build),
        Some(&preserved_poster),
        1,
        Utc::now() - Duration::minutes(10),
    )
    .await?;
    let retried = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(retried.failed, 1, "{retried:?}");
    let kept = fx
        .artifact(proof_carrier)
        .await?
        .ok_or("proof carrier missing")?;
    assert_eq!(kept.state, "unavailable");
    assert_eq!(kept.attempts, 2);
    assert_eq!(
        kept.poster_sha256.as_deref(),
        Some(preserved_poster.as_str())
    );
    assert_eq!(kept.build_key.as_deref(), Some(retired_build.as_str()));
    let proof_identity = fx
        .identity(proof_carrier)
        .await?
        .ok_or("proof identity missing")?;
    assert!(proof_identity.proof_available);
    assert_eq!(
        proof_identity.poster_sha256.as_deref(),
        Some(preserved_poster.as_str())
    );
    assert_eq!(invocation_count(), 1);
    Ok(())
}

#[tokio::test]
async fn retained_pair_mapping_recovers_once_and_rolls_back() -> Result<(), BoxError> {
    const NAME: &str = "retained_pair_mapping_recovers_once_and_rolls_back";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-map").await? else {
        return Ok(());
    };
    let body = scene();
    let font = agents_motion::font_manifest_hash();
    let design = motion_design_revision(None);
    let (old, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let (current, _) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    // Before the retained image is available, both saved builds stay explicitly unavailable.
    let blocked = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(blocked.failed, 2, "{blocked:?}");
    assert_eq!(blocked.rendered, 0, "{blocked:?}");
    for prism_id in [old, current] {
        let row = fx.artifact(prism_id).await?.ok_or("blocked row missing")?;
        assert_eq!(row.state, "unavailable");
        assert_eq!(row.attempts, 1);
        assert_eq!(row.build_key, None);
    }
    assert!(docker_calls().is_empty());

    // Restoring the mapping for N while N+1 is active recovers each saved build once.
    let gate = std::env::var("MOTION_TEST_DOCKER_GATE")?;
    std::fs::write(&gate, "1")?;
    for prism_id in [old, current] {
        fx.set_updated_at(prism_id, Utc::now() - Duration::minutes(10))
            .await?;
    }
    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 2, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    let old_row = fx.artifact(old).await?.ok_or("old row missing")?;
    assert_eq!(old_row.state, "ready");
    assert_eq!(old_row.attempts, 2);
    assert_eq!(old_row.engine_fingerprint, RETIRED_ENGINE);
    assert_eq!(old_row.font_manifest_hash, font);
    assert_eq!(old_row.design_revision, design);
    assert_eq!(
        old_row.build_key.as_deref(),
        Some(empty_build(&body, RETIRED_ENGINE)?.as_str())
    );
    let calls = docker_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls.first().is_some_and(|line| {
            line.contains(&format!("repo/render@sha256:{}", "a".repeat(64)))
        })
    );
    assert!(
        calls.get(1).is_some_and(|line| {
            line.contains(&format!("repo/render@sha256:{}", "b".repeat(64)))
        })
    );
    // Replay does not run the renderer again.
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, old, 1).await?,
        RenderOutcome::Skipped
    );
    assert_eq!(docker_calls().len(), 2);

    // Rollback view: a ready build from another retained engine coexists untouched.
    let (rollback, rollback_sha) = fx.create_prism(&body, ROLLBACK_ENGINE).await?;
    let rollback_build = empty_build(&body, ROLLBACK_ENGINE)?;
    let poster = "c".repeat(64);
    fx.seed_artifact(
        rollback,
        &rollback_sha,
        "ready",
        ROLLBACK_ENGINE,
        &font,
        &design,
        Some(&rollback_build),
        Some(&poster),
        1,
        Utc::now() - Duration::minutes(10),
    )
    .await?;
    let sweep = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(sweep.rendered + sweep.failed, 0, "{sweep:?}");
    let kept_old = fx.artifact(old).await?.ok_or("old row missing")?;
    assert_eq!(kept_old.engine_fingerprint, RETIRED_ENGINE);
    assert_eq!(kept_old.build_key, old_row.build_key);
    assert_eq!(kept_old.attempts, 2);
    let kept_current = fx.artifact(current).await?.ok_or("current row missing")?;
    assert_eq!(
        kept_current.engine_fingerprint,
        agents_motion::ENGINE_FINGERPRINT
    );
    assert_eq!(kept_current.attempts, 2);
    let kept_rollback = fx.artifact(rollback).await?.ok_or("rollback row missing")?;
    assert_eq!(kept_rollback.state, "ready");
    assert_eq!(kept_rollback.engine_fingerprint, ROLLBACK_ENGINE);
    assert_eq!(
        kept_rollback.build_key.as_deref(),
        Some(rollback_build.as_str())
    );
    assert_eq!(
        kept_rollback.poster_sha256.as_deref(),
        Some(poster.as_str())
    );
    assert_eq!(docker_calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn missing_image_stays_unavailable_and_recovers_after_restore() -> Result<(), BoxError> {
    const NAME: &str = "missing_image_stays_unavailable_and_recovers_after_restore";
    if !enter_child(NAME, "ffmpeg").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-image").await? else {
        return Ok(());
    };
    let (body, hash) = asset_scene();
    let (prism_id, _) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, Some(fx.user)).await?;
        sqlx::query(
            "INSERT INTO chat_attachments \
               (id, tenant_id, user_id, filename, mime_type, kind, byte_size, sha256, \
                object_key, extracted_text, page_count, visual_page_keys, is_incognito) \
             VALUES ($1, $2, $3, 'pack.png', 'image/png', 'image', $4, $5, 'seed/pack.png', \
                     '', 1, '[]', false)",
        )
        .bind(ASSET_ID)
        .bind(fx.tenant.as_uuid())
        .bind(fx.user.as_uuid())
        .bind(i64::try_from(SOURCE_PNG.len()).unwrap_or(0))
        .bind(&hash)
        .execute(tx.conn())
        .await?;
        store_version_file_grants(
            tx.conn(),
            fx.tenant.as_uuid(),
            prism_id,
            1,
            &[FrozenMotionFile {
                asset_id: "pack".to_owned(),
                file_id: ASSET_ID,
                source_kind: "chat_attachment".to_owned(),
                authorized_user_id: fx.user.as_uuid(),
                sha256: hash.clone(),
                mime: "image/png".to_owned(),
                byte_size: i64::try_from(SOURCE_PNG.len()).unwrap_or(0),
                rendition_id: None,
            }],
        )
        .await
        .map_err(|_| "grant")?;
        tx.commit().await?;
    }
    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(invocation_count(), 0);
    let missing = fx.artifact(prism_id).await?.ok_or("missing-image row")?;
    assert_eq!(missing.state, "unavailable");
    assert_eq!(missing.error_code.as_deref(), Some("asset_unavailable"));
    assert_eq!(missing.attempts, 1);
    assert_eq!(missing.poster_sha256, None);
    assert_eq!(
        fx.identity(prism_id).await?.map(|value| value.state),
        Some("unavailable".to_owned())
    );
    // Backoff holds the retry, then restoring the image lets the same saved build recover once.
    let held = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(held.failed, 0, "{held:?}");
    assert_eq!(
        fx.artifact(prism_id).await?.map(|row| row.attempts),
        Some(1)
    );
    // The frozen grant resolves through the chat attachment's stored object key.
    let path = fx.storage_root.join("seed/pack.png");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, SOURCE_PNG)?;
    fx.set_updated_at(prism_id, Utc::now() - Duration::minutes(10))
        .await?;
    let restored = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(restored.rendered, 1, "{restored:?}");
    assert_eq!(invocation_count(), 1);
    let ready = fx.artifact(prism_id).await?.ok_or("restored row")?;
    assert_eq!(ready.state, "ready");
    assert_eq!(ready.attempts, 2);
    assert!(ready.poster_sha256.is_some());
    assert!(ready.normalized_media_sha256.is_some());
    Ok(())
}

#[tokio::test]
async fn legacy_metadata_recovers_verified_or_stays_explicitly_unavailable() -> Result<(), BoxError>
{
    let Some(fx) = Fx::new("n09-legacy").await? else {
        return Ok(());
    };
    let body = scene();
    let font = agents_motion::font_manifest_hash();
    let design = motion_design_revision(None);
    let build = empty_build(&body, agents_motion::ENGINE_FINGERPRINT)?;
    let poster = "d".repeat(64);
    let (good, good_sha) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    fx.seed_artifact(
        good,
        &good_sha,
        "ready",
        agents_motion::ENGINE_FINGERPRINT,
        "",
        "",
        Some(&build),
        Some(&poster),
        1,
        Utc::now(),
    )
    .await?;
    // Seed empty legacy metadata again because seed_artifact fills the current design/media.
    let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
    sqlx::query(
        "UPDATE prism_motion_artifacts SET font_manifest_hash = '', \
           normalized_media_sha256 = NULL, design_revision = '' WHERE tenant_id = $1 AND prism_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(good)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let recovered = fx.identity(good).await?.ok_or("legacy identity missing")?;
    assert_eq!(recovered.state, "ready");
    assert!(recovered.legacy_recovered);
    assert_eq!(recovered.build_key.as_deref(), Some(build.as_str()));
    assert_eq!(recovered.font_manifest_hash.as_deref(), Some(font.as_str()));
    let stored = fx.artifact(good).await?.ok_or("legacy row missing")?;
    assert_eq!(stored.font_manifest_hash, font);
    assert_eq!(stored.design_revision, design);
    assert!(stored.normalized_media_sha256.is_some());
    assert!(stored.approved_at.is_some());
    let again = fx.identity(good).await?.ok_or("legacy identity missing")?;
    assert!(!again.legacy_recovered);

    let (bad, bad_sha) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    fx.seed_artifact(
        bad,
        &bad_sha,
        "ready",
        agents_motion::ENGINE_FINGERPRINT,
        "",
        "",
        Some(&"f".repeat(64)),
        Some(&poster),
        1,
        Utc::now(),
    )
    .await?;
    {
        let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts SET font_manifest_hash = '', \
               normalized_media_sha256 = NULL, design_revision = '' WHERE tenant_id = $1 AND prism_id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(bad)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let unverified = fx
        .identity(bad)
        .await?
        .ok_or("legacy bad identity missing")?;
    assert_eq!(unverified.state, "unavailable");
    assert_eq!(
        unverified.error_code.as_deref(),
        Some(IDENTITY_UNAVAILABLE_CODE)
    );
    assert_eq!(unverified.build_key, None);
    assert!(unverified.proof_available);
    assert_eq!(unverified.poster_sha256.as_deref(), Some(poster.as_str()));
    // The render claim refuses and marks the unverifiable ready row unavailable, preserving proof.
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, bad, 1).await,
        Err(IDENTITY_UNAVAILABLE_CODE)
    );
    let marked = fx.artifact(bad).await?.ok_or("marked row missing")?;
    assert_eq!(marked.state, "unavailable");
    assert_eq!(marked.attempts, 1);
    assert_eq!(marked.poster_sha256.as_deref(), Some(poster.as_str()));
    assert_eq!(marked.build_key.as_deref(), Some("f".repeat(64).as_str()));
    // A permanently unverifiable identity is terminal and never retried by the sweep.
    fx.set_updated_at(bad, Utc::now() - Duration::minutes(10))
        .await?;
    let terminal = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(
        terminal.rendered + terminal.skipped + terminal.failed,
        0,
        "{terminal:?}"
    );
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, bad, 1).await?,
        RenderOutcome::Skipped
    );
    let kept_terminal = fx.artifact(bad).await?.ok_or("terminal row missing")?;
    assert_eq!(kept_terminal.attempts, 1);
    assert_eq!(
        kept_terminal.error_code.as_deref(),
        Some(IDENTITY_UNAVAILABLE_CODE)
    );

    let (missing, missing_sha) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    let mut tx = fx.app.begin_tenant(fx.tenant, None).await?;
    sqlx::query("DELETE FROM prism_motion_artifacts WHERE tenant_id = $1 AND prism_id = $2")
        .bind(fx.tenant.as_uuid())
        .bind(missing)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let explicit = fx
        .identity(missing)
        .await?
        .ok_or("missing identity absent")?;
    assert_eq!(explicit.state, "unavailable");
    assert_eq!(
        explicit.error_code.as_deref(),
        Some(IDENTITY_UNAVAILABLE_CODE)
    );
    assert_eq!(explicit.build_key, None);
    assert!(!explicit.proof_available);
    let _ = missing_sha;
    Ok(())
}

#[tokio::test]
async fn concurrent_claims_render_saved_identity_once() -> Result<(), BoxError> {
    const NAME: &str = "concurrent_claims_render_saved_identity_once";
    if !enter_child(NAME, "direct").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-concurrent").await? else {
        return Ok(());
    };
    let body = scene();
    let (prism_id, _) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
    let left = {
        let (pool, store, tenant, barrier) = (
            fx.maint.clone(),
            fx.store.clone(),
            fx.tenant,
            std::sync::Arc::clone(&barrier),
        );
        tokio::spawn(async move {
            barrier.wait().await;
            render_motion_artifacts(&pool, &store, tenant, prism_id, 1).await
        })
    };
    let right = {
        let (pool, store, tenant) = (fx.maint.clone(), fx.store.clone(), fx.tenant);
        tokio::spawn(async move {
            barrier.wait().await;
            render_motion_artifacts(&pool, &store, tenant, prism_id, 1).await
        })
    };
    let results = [left.await?, right.await?];
    assert_eq!(
        results
            .iter()
            .filter(|result| **result == Ok(RenderOutcome::Rendered))
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results
            .iter()
            .filter(|result| **result == Ok(RenderOutcome::Skipped))
            .count(),
        1,
        "{results:?}"
    );
    assert_eq!(invocation_count(), 1);
    let row = fx.artifact(prism_id).await?.ok_or("claimed row missing")?;
    assert_eq!(row.state, "ready");
    assert_eq!(row.attempts, 1);
    assert_eq!(row.engine_fingerprint, agents_motion::ENGINE_FINGERPRINT);
    Ok(())
}

#[path = "motion_identity_rearm.rs"]
mod rearm;
