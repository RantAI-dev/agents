//! N09 bounded artifact re-arm proofs: exhaustion recovery, atomicity, proof preservation and
//! real retained-engine configuration changes.

use std::path::PathBuf;

use agents_worker::motion::{
    FrozenMotionFile, IDENTITY_UNAVAILABLE_CODE, RenderOutcome, motion_tenants,
    rearm_unavailable_artifacts, render_motion_artifacts, store_version_file_grants,
    sweep_motion_tenant,
};
use chrono::{Duration, Utc};
use serde_json::Value;
use uuid::Uuid;

use super::*;

impl Fx {
    async fn set_recovery(
        &self,
        prism_id: Uuid,
        state: &str,
        error_code: Option<&str>,
        attempts: i32,
        recovery_key: &str,
        updated_at: DateTime<Utc>,
    ) -> Result<(), BoxError> {
        let mut tx = self.app.begin_tenant(self.tenant, None).await?;
        sqlx::query(
            "UPDATE prism_motion_artifacts \
             SET state = $3, error_code = $4, attempts = $5, recovery_key = $6, \
                 updated_at = $7, claimed_at = NULL \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .bind(state)
        .bind(error_code)
        .bind(attempts)
        .bind(recovery_key)
        .bind(updated_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn exhaust_retired_retries(fx: &Fx, prism_id: Uuid) -> Result<ArtifactRow, BoxError> {
    for expected in 1..=3_i32 {
        if expected > 1 {
            fx.set_updated_at(prism_id, Utc::now() - Duration::minutes(10))
                .await?;
        }
        let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
        assert_eq!(report.failed, 1, "{report:?}");
        let row = fx.artifact(prism_id).await?.ok_or("retired row missing")?;
        assert_eq!(row.state, "unavailable");
        assert_eq!(row.attempts, expected);
        assert_eq!(row.error_code.as_deref(), Some("sandbox_unavailable"));
    }
    fx.artifact(prism_id)
        .await?
        .ok_or_else(|| "exhausted row missing".into())
}

#[tokio::test]
async fn exhausted_retired_cut_rearms_when_retained_pair_recovers() -> Result<(), BoxError> {
    const NAME: &str = "exhausted_retired_cut_rearms_when_retained_pair_recovers";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-rearm-map").await? else {
        return Ok(());
    };
    let body = scene();
    let font = agents_motion::font_manifest_hash();
    let design = motion_design_revision(None);
    let (old, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let exhausted = exhaust_retired_retries(&fx, old).await?;
    assert_eq!(exhausted.attempts, 3);
    assert!(!exhausted.recovery_key.is_empty());
    assert_eq!(exhausted.recovery_generation, 0);
    assert_eq!(exhausted.build_key, None);
    assert_eq!(exhausted.poster_sha256, None);
    assert!(docker_calls().is_empty());
    assert!(
        motion_tenants(&fx.maint).await?.contains(&fx.tenant),
        "exhausted transient artifact must keep its tenant discoverable"
    );

    // Unchanged missing configuration cannot spin: no render, no attempt growth, no re-arm.
    fx.set_updated_at(old, Utc::now() - Duration::days(10))
        .await?;
    let unchanged = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(
        unchanged.rendered + unchanged.skipped + unchanged.failed,
        0,
        "{unchanged:?}"
    );
    let kept = fx.artifact(old).await?.ok_or("kept row missing")?;
    assert_eq!(kept.attempts, 3);
    assert_eq!(kept.recovery_generation, 0);
    assert!(docker_calls().is_empty());
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, old, 1).await?,
        RenderOutcome::Skipped
    );

    // A fresh positive control for the same retired engine proves the retained pair works.
    let (control, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let gate = std::env::var("MOTION_TEST_DOCKER_GATE")?;
    std::fs::write(&gate, "1")?;
    fx.set_updated_at(old, Utc::now() - Duration::days(10))
        .await?;
    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 2, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    let old_row = fx.artifact(old).await?.ok_or("old row missing")?;
    assert_eq!(old_row.state, "ready");
    assert_eq!(old_row.attempts, 1);
    assert_eq!(old_row.recovery_generation, 1);
    assert_eq!(old_row.engine_fingerprint, RETIRED_ENGINE);
    assert_eq!(old_row.font_manifest_hash, font);
    assert_eq!(old_row.design_revision, design);
    assert_eq!(
        old_row.build_key.as_deref(),
        Some(empty_build(&body, RETIRED_ENGINE)?.as_str())
    );
    assert!(old_row.poster_sha256.is_some());
    let control_row = fx.artifact(control).await?.ok_or("control row missing")?;
    assert_eq!(control_row.state, "ready");
    assert_eq!(control_row.attempts, 1);
    assert_eq!(control_row.recovery_generation, 0);
    assert_eq!(control_row.engine_fingerprint, RETIRED_ENGINE);
    let calls = docker_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls
            .iter()
            .all(|line| { line.contains(&format!("repo/render@sha256:{}", "a".repeat(64))) })
    );

    // Once ready, the re-armed cut replays without another renderer or re-arm.
    let again = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(again.rendered + again.failed, 0, "{again:?}");
    assert_eq!(docker_calls().len(), 2);
    assert_eq!(
        fx.artifact(old).await?.map(|row| row.recovery_generation),
        Some(1)
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_rearms_recover_exhausted_cut_once() -> Result<(), BoxError> {
    const NAME: &str = "concurrent_rearms_recover_exhausted_cut_once";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-rearm-concurrent").await? else {
        return Ok(());
    };
    let body = scene();
    let font = agents_motion::font_manifest_hash();
    let design = motion_design_revision(None);
    let (old, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    exhaust_retired_retries(&fx, old).await?;
    let (control, control_sha) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let control_build = empty_build(&body, RETIRED_ENGINE)?;
    fx.seed_artifact(
        control,
        &control_sha,
        "ready",
        RETIRED_ENGINE,
        &font,
        &design,
        Some(&control_build),
        Some(&"e".repeat(64)),
        1,
        Utc::now(),
    )
    .await?;
    let gate = std::env::var("MOTION_TEST_DOCKER_GATE")?;
    std::fs::write(&gate, "1")?;
    fx.set_updated_at(old, Utc::now() - Duration::days(10))
        .await?;
    // Hold the artifact row lock so both sweeps reach the conditional re-arm UPDATE before either
    // can commit it; releasing the lock makes the atomic fence decide the single winner.
    let mut lock_tx = fx.app.begin_tenant(fx.tenant, None).await?;
    let locked: Option<Uuid> = sqlx::query_scalar(
        "SELECT prism_id FROM prism_motion_artifacts \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 1 FOR UPDATE",
    )
    .bind(fx.tenant.as_uuid())
    .bind(old)
    .fetch_optional(lock_tx.conn())
    .await?;
    assert_eq!(locked, Some(old));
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
            sweep_motion_tenant(&pool, &store, tenant, 50).await
        })
    };
    let right = {
        let (pool, store, tenant) = (fx.maint.clone(), fx.store.clone(), fx.tenant);
        tokio::spawn(async move {
            barrier.wait().await;
            sweep_motion_tenant(&pool, &store, tenant, 50).await
        })
    };
    let mut contenders = 0_i64;
    for _ in 0..300 {
        contenders = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock' \
               AND query LIKE 'UPDATE prism_motion_artifacts%'",
        )
        .fetch_one(fx.maint.raw_pool())
        .await?;
        if contenders >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        contenders >= 2,
        "both recoveries must contend on the artifact row lock: {contenders}"
    );
    lock_tx.commit().await?;
    let results = [left.await??, right.await??];
    assert_eq!(
        results.iter().map(|report| report.rendered).sum::<u64>(),
        1,
        "{results:?}"
    );
    assert_eq!(
        results.iter().map(|report| report.failed).sum::<u64>(),
        0,
        "{results:?}"
    );
    let row = fx.artifact(old).await?.ok_or("old row missing")?;
    assert_eq!(row.state, "ready");
    assert_eq!(row.attempts, 1);
    assert_eq!(row.recovery_generation, 1);
    assert_eq!(row.engine_fingerprint, RETIRED_ENGINE);
    assert_eq!(docker_calls().len(), 1, "{:?}", docker_calls());
    let untouched = fx.artifact(control).await?.ok_or("control row missing")?;
    assert_eq!(untouched.recovery_generation, 0);
    assert_eq!(untouched.attempts, 1);
    Ok(())
}

#[tokio::test]
async fn rearm_preserves_last_proof_and_skips_terminal_identity_unavailable() -> Result<(), BoxError>
{
    const NAME: &str = "rearm_preserves_last_proof_and_skips_terminal_identity_unavailable";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-rearm-proof").await? else {
        return Ok(());
    };
    let body = scene();
    let font = agents_motion::font_manifest_hash();
    let design = motion_design_revision(None);
    let (peer, peer_sha) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let retired_build = empty_build(&body, RETIRED_ENGINE)?;
    fx.seed_artifact(
        peer,
        &peer_sha,
        "ready",
        RETIRED_ENGINE,
        &font,
        &design,
        Some(&retired_build),
        Some(&"e".repeat(64)),
        1,
        Utc::now(),
    )
    .await?;

    let (proof_carrier, proof_sha) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let poster = "9".repeat(64);
    fx.seed_artifact(
        proof_carrier,
        &proof_sha,
        "unavailable",
        RETIRED_ENGINE,
        &font,
        &design,
        Some(&retired_build),
        Some(&poster),
        3,
        Utc::now() - Duration::days(10),
    )
    .await?;
    fx.set_recovery(
        proof_carrier,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        &format!("engine=absent:{RETIRED_ENGINE};assets=none;peer=0"),
        Utc::now() - Duration::days(10),
    )
    .await?;
    let rearmed = rearm_unavailable_artifacts(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert!(rearmed.contains(&(proof_carrier, 1)), "{rearmed:?}");
    let pending = fx.artifact(proof_carrier).await?.ok_or("carrier missing")?;
    assert_eq!(pending.state, "pending");
    assert_eq!(pending.attempts, 0);
    assert_eq!(pending.recovery_generation, 1);
    assert_eq!(pending.poster_sha256.as_deref(), Some(poster.as_str()));
    assert_eq!(pending.build_key.as_deref(), Some(retired_build.as_str()));
    assert_eq!(pending.error_code, None);
    // The missing gate keeps the retry failing, and the last proof survives that failure too.
    let failed = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(failed.failed, 1, "{failed:?}");
    let kept = fx.artifact(proof_carrier).await?.ok_or("carrier missing")?;
    assert_eq!(kept.state, "unavailable");
    assert_eq!(kept.attempts, 1);
    assert_eq!(kept.recovery_generation, 1);
    assert_eq!(kept.poster_sha256.as_deref(), Some(poster.as_str()));
    assert_eq!(kept.build_key.as_deref(), Some(retired_build.as_str()));

    // A permanently unverifiable identity is terminal even when a peer and route are available.
    let (terminal, terminal_sha) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    fx.seed_artifact(
        terminal,
        &terminal_sha,
        "unavailable",
        RETIRED_ENGINE,
        &font,
        &design,
        Some(&retired_build),
        Some(&poster),
        3,
        Utc::now() - Duration::days(10),
    )
    .await?;
    fx.set_recovery(
        terminal,
        "unavailable",
        Some(IDENTITY_UNAVAILABLE_CODE),
        3,
        "stale",
        Utc::now() - Duration::days(10),
    )
    .await?;
    assert!(
        !motion_tenants(&fx.maint).await?.contains(&fx.tenant),
        "a terminal identity_unavailable row must not keep its tenant due"
    );
    let terminal_report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(
        terminal_report.rendered + terminal_report.skipped + terminal_report.failed,
        0,
        "{terminal_report:?}"
    );
    let kept_terminal = fx.artifact(terminal).await?.ok_or("terminal missing")?;
    assert_eq!(kept_terminal.state, "unavailable");
    assert_eq!(kept_terminal.attempts, 3);
    assert_eq!(kept_terminal.recovery_generation, 0);
    assert_eq!(
        kept_terminal.poster_sha256.as_deref(),
        Some(poster.as_str())
    );
    assert_eq!(
        render_motion_artifacts(&fx.maint, &fx.store, fx.tenant, terminal, 1).await?,
        RenderOutcome::Skipped
    );

    // A changed key alone cannot re-arm when the saved engine is still not configured.
    let (hidden, hidden_sha) = fx.create_prism(&body, "motion-engine/absent-n").await?;
    fx.seed_artifact(
        hidden,
        &hidden_sha,
        "unavailable",
        "motion-engine/absent-n",
        &font,
        &design,
        Some(&retired_build),
        Some(&poster),
        3,
        Utc::now() - Duration::days(10),
    )
    .await?;
    fx.set_recovery(
        hidden,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "stale-hidden-key",
        Utc::now() - Duration::days(10),
    )
    .await?;
    let hidden_report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(
        hidden_report.rendered + hidden_report.skipped + hidden_report.failed,
        0,
        "{hidden_report:?}"
    );
    let kept_hidden = fx.artifact(hidden).await?.ok_or("hidden row missing")?;
    assert_eq!(kept_hidden.state, "unavailable");
    assert_eq!(kept_hidden.attempts, 3);
    assert_eq!(kept_hidden.recovery_generation, 0);
    assert_eq!(kept_hidden.poster_sha256.as_deref(), Some(poster.as_str()));
    assert_eq!(
        kept_hidden.build_key.as_deref(),
        Some(retired_build.as_str())
    );
    Ok(())
}

#[tokio::test]
async fn exhausted_missing_asset_recovers_after_restore() -> Result<(), BoxError> {
    const NAME: &str = "exhausted_missing_asset_recovers_after_restore";
    if !enter_child(NAME, "ffmpeg").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-asset-exhausted").await? else {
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
    for attempt in 1..=3_i32 {
        if attempt > 1 {
            fx.set_updated_at(prism_id, Utc::now() - Duration::minutes(10))
                .await?;
        }
        let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
        assert_eq!(report.failed, 1, "{report:?}");
        let row = fx.artifact(prism_id).await?.ok_or("asset row missing")?;
        assert_eq!(row.state, "unavailable");
        assert_eq!(row.attempts, attempt);
        assert_eq!(row.error_code.as_deref(), Some("asset_unavailable"));
        assert!(
            row.recovery_key
                .contains("assets=unavailable:asset_unavailable")
        );
    }
    // Unchanged missing asset cannot spin or re-arm.
    fx.set_updated_at(prism_id, Utc::now() - Duration::days(10))
        .await?;
    let held = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(held.failed + held.rendered, 0, "{held:?}");
    assert_eq!(
        fx.artifact(prism_id)
            .await?
            .map(|row| row.recovery_generation),
        Some(0)
    );
    assert_eq!(invocation_count(), 0);
    // A peer for the same engine changes the availability key, but the missing asset still blocks
    // re-arming until the asset itself returns.
    let (peer, peer_sha) = fx
        .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
        .await?;
    fx.seed_artifact(
        peer,
        &peer_sha,
        "ready",
        agents_motion::ENGINE_FINGERPRINT,
        &agents_motion::font_manifest_hash(),
        &motion_design_revision(None),
        Some(&"e".repeat(64)),
        Some(&"f".repeat(64)),
        1,
        Utc::now(),
    )
    .await?;
    let still_missing = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(
        still_missing.failed + still_missing.rendered,
        0,
        "{still_missing:?}"
    );
    let kept_missing = fx.artifact(prism_id).await?.ok_or("missing asset row")?;
    assert_eq!(kept_missing.attempts, 3);
    assert_eq!(kept_missing.recovery_generation, 0);
    assert_eq!(invocation_count(), 0);
    let path = fx.storage_root.join("seed/pack.png");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, SOURCE_PNG)?;
    fx.set_updated_at(prism_id, Utc::now() - Duration::days(10))
        .await?;
    let restored = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(restored.rendered, 1, "{restored:?}");
    assert_eq!(invocation_count(), 1);
    let ready = fx
        .artifact(prism_id)
        .await?
        .ok_or("restored asset row missing")?;
    assert_eq!(ready.state, "ready");
    assert_eq!(ready.attempts, 1);
    assert_eq!(ready.recovery_generation, 1);
    assert!(ready.poster_sha256.is_some());
    Ok(())
}

impl Fx {
    fn state_json(&self, old: Uuid, current: Uuid) -> Value {
        json!({
            "tenant": self.tenant.as_uuid().to_string(),
            "user": self.user.as_uuid().to_string(),
            "storage_root": self.storage_root.to_string_lossy(),
            "old": old.to_string(),
            "current": current.to_string(),
        })
    }

    async fn resume(state: &Value) -> Result<Option<Self>, BoxError> {
        let Some((migrator_url, app_url, maint_url)) = test_urls()? else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let app = DbPool::connect(&app_url, 8).await?;
        let maint = DbPool::connect(&maint_url, 8).await?;
        let tenant = TenantId::from_uuid(Uuid::parse_str(
            state
                .get("tenant")
                .and_then(Value::as_str)
                .ok_or("tenant")?,
        )?);
        let user = UserId::from_uuid(Uuid::parse_str(
            state.get("user").and_then(Value::as_str).ok_or("user")?,
        )?);
        let storage_root = PathBuf::from(
            state
                .get("storage_root")
                .and_then(Value::as_str)
                .ok_or("storage_root")?,
        );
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
}

fn mapping_docker_script() -> &'static str {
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
"#
}

async fn run_map_phase_child(
    test_name: &str,
    phase: &str,
    envs: &[(String, String)],
) -> Result<(), BoxError> {
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env("MOTION_IDENTITY_MAP_PHASE", phase);
    for (key, value) in envs {
        command.env(key, value);
    }
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "map phase {phase} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(())
}

async fn actual_map_phase(phase: &str) -> Result<(), BoxError> {
    let state_path = PathBuf::from(std::env::var("MOTION_IDENTITY_MAP_STATE")?);
    if phase == "absent" {
        let Some(fx) = Fx::new("n09-actual-map").await? else {
            return Ok(());
        };
        let body = scene();
        let font = agents_motion::font_manifest_hash();
        let design = motion_design_revision(None);
        let (old, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
        let (current, _) = fx
            .create_prism(&body, agents_motion::ENGINE_FINGERPRINT)
            .await?;
        std::fs::write(&state_path, fx.state_json(old, current).to_string())?;
        let first = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
        assert_eq!(first.rendered, 1, "{first:?}");
        assert_eq!(first.failed, 1, "{first:?}");
        let blocked = fx.artifact(old).await?.ok_or("old row missing")?;
        assert_eq!(blocked.state, "unavailable");
        assert_eq!(blocked.attempts, 1);
        assert_eq!(blocked.engine_fingerprint, RETIRED_ENGINE);
        assert_eq!(blocked.error_code.as_deref(), Some("sandbox_unavailable"));
        assert_eq!(blocked.build_key, None);
        let active = fx.artifact(current).await?.ok_or("current row missing")?;
        assert_eq!(active.state, "ready");
        assert_eq!(active.attempts, 1);
        assert_eq!(active.engine_fingerprint, agents_motion::ENGINE_FINGERPRINT);
        assert_eq!(
            active.build_key.as_deref(),
            Some(empty_build(&body, agents_motion::ENGINE_FINGERPRINT)?.as_str())
        );
        for _ in 2..=3 {
            fx.set_updated_at(old, Utc::now() - Duration::minutes(10))
                .await?;
            let retry = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
            assert_eq!(retry.failed, 1, "{retry:?}");
            assert_eq!(retry.rendered, 0, "{retry:?}");
        }
        let exhausted = fx.artifact(old).await?.ok_or("exhausted row missing")?;
        assert_eq!(exhausted.state, "unavailable");
        assert_eq!(exhausted.attempts, 3);
        assert_eq!(exhausted.recovery_generation, 0);
        assert!(!exhausted.recovery_key.is_empty());
        assert_eq!(exhausted.engine_fingerprint, RETIRED_ENGINE);
        assert_eq!(exhausted.font_manifest_hash, font);
        assert_eq!(exhausted.design_revision, design);
        let held = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
        assert_eq!(held.rendered + held.skipped + held.failed, 0, "{held:?}");
        let calls = docker_calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(
            calls.first().is_some_and(
                |line| line.contains(&format!("repo/render@sha256:{}", "b".repeat(64)))
            )
        );
        return Ok(());
    }
    let state: Value = serde_json::from_str(&std::fs::read_to_string(&state_path)?)?;
    let old = Uuid::parse_str(state.get("old").and_then(Value::as_str).ok_or("old")?)?;
    let current = Uuid::parse_str(
        state
            .get("current")
            .and_then(Value::as_str)
            .ok_or("current")?,
    )?;
    let Some(fx) = Fx::resume(&state).await? else {
        return Ok(());
    };
    let body = scene();
    let before = fx.artifact(old).await?.ok_or("old row missing")?;
    assert_eq!(before.state, "unavailable");
    assert_eq!(before.attempts, 3);
    assert_eq!(before.recovery_generation, 0);
    let active_before = fx.artifact(current).await?.ok_or("current row missing")?;
    assert_eq!(active_before.state, "ready");
    assert_eq!(active_before.attempts, 1);
    fx.set_updated_at(old, Utc::now() - Duration::days(10))
        .await?;
    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 1, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    let recovered = fx.artifact(old).await?.ok_or("recovered row missing")?;
    assert_eq!(recovered.state, "ready");
    assert_eq!(recovered.attempts, 1);
    assert_eq!(recovered.recovery_generation, 1);
    assert_eq!(recovered.engine_fingerprint, RETIRED_ENGINE);
    assert_eq!(
        recovered.build_key.as_deref(),
        Some(empty_build(&body, RETIRED_ENGINE)?.as_str())
    );
    assert_ne!(
        recovered.build_key.as_deref(),
        Some(empty_build(&body, agents_motion::ENGINE_FINGERPRINT)?.as_str())
    );
    assert!(recovered.poster_sha256.is_some());
    let active = fx.artifact(current).await?.ok_or("active row missing")?;
    assert_eq!(active.state, "ready");
    assert_eq!(active.attempts, 1);
    assert_eq!(active.recovery_generation, 0);
    assert_eq!(active.engine_fingerprint, agents_motion::ENGINE_FINGERPRINT);
    assert_eq!(active.build_key, active_before.build_key);
    assert_eq!(active.poster_sha256, active_before.poster_sha256);
    let calls = docker_calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(
        calls
            .first()
            .is_some_and(|line| line.contains(&format!("repo/render@sha256:{}", "b".repeat(64))))
    );
    assert!(
        calls
            .get(1)
            .is_some_and(|line| line.contains(&format!("repo/render@sha256:{}", "a".repeat(64))))
    );
    let again = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(again.rendered + again.failed, 0, "{again:?}");
    assert_eq!(docker_calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn actual_map_absent_then_restored_recovers_n_with_n_plus_one_active() -> Result<(), BoxError>
{
    const NAME: &str = "actual_map_absent_then_restored_recovers_n_with_n_plus_one_active";
    if let Ok(phase) = std::env::var("MOTION_IDENTITY_MAP_PHASE") {
        return actual_map_phase(&phase).await;
    }
    if test_urls()?.is_none() {
        return Ok(());
    }
    let Some(real_bin) = child_binary() else {
        eprintln!("skipped actual map test: agents-motion-render not built");
        return Ok(());
    };
    let dir = std::env::temp_dir().join(format!(
        "motion-identity-map-phases-{}-{}",
        Uuid::now_v7().simple(),
        std::process::id()
    ));
    std::fs::create_dir_all(&dir)?;
    let gate = dir.join("docker.gate");
    std::fs::write(&gate, "1")?;
    let docker = dir.join("docker.sh");
    executable(&docker, mapping_docker_script())?;
    let log = dir.join("docker.log");
    let state = dir.join("state.json");
    let envs = vec![
        (
            "RANTAI_SANDBOX_DOCKER_BIN".to_owned(),
            docker.to_string_lossy().into_owned(),
        ),
        (
            "MOTION_TEST_REAL_BIN".to_owned(),
            real_bin.to_string_lossy().into_owned(),
        ),
        (
            "MOTION_TEST_DOCKER_GATE".to_owned(),
            gate.to_string_lossy().into_owned(),
        ),
        (
            "MOTION_TEST_DOCKER_LOG".to_owned(),
            log.to_string_lossy().into_owned(),
        ),
        (
            "MOTION_IDENTITY_MAP_STATE".to_owned(),
            state.to_string_lossy().into_owned(),
        ),
        ("MOTION_RENDER_SKIP_SELFTEST".to_owned(), "1".to_owned()),
        ("MOTION_RENDER_TIMEOUT_MS".to_owned(), "30000".to_owned()),
    ];
    let test_name = std::thread::current().name().unwrap_or(NAME).to_owned();
    let mut absent_envs = envs.clone();
    absent_envs.push((
        "MOTION_RENDER_IMAGES".to_owned(),
        format!(
            r#"{{"{}":"repo/render@sha256:{}"}}"#,
            agents_motion::ENGINE_FINGERPRINT,
            "b".repeat(64)
        ),
    ));
    run_map_phase_child(&test_name, "absent", &absent_envs).await?;
    let mut restored_envs = envs;
    restored_envs.push((
        "MOTION_RENDER_IMAGES".to_owned(),
        format!(
            r#"{{"{RETIRED_ENGINE}":"repo/render@sha256:{}","{}":"repo/render@sha256:{}"}}"#,
            "a".repeat(64),
            agents_motion::ENGINE_FINGERPRINT,
            "b".repeat(64)
        ),
    ));
    run_map_phase_child(&test_name, "restored", &restored_envs).await?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn legacy_exhausted_row_waits_for_baseline_then_rearms_with_peer() -> Result<(), BoxError> {
    const NAME: &str = "legacy_exhausted_row_waits_for_baseline_then_rearms_with_peer";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-rearm-legacy").await? else {
        return Ok(());
    };
    let body = scene();
    let font = agents_motion::font_manifest_hash();
    let design = motion_design_revision(None);
    let (legacy, legacy_sha) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let retired_build = empty_build(&body, RETIRED_ENGINE)?;
    fx.seed_artifact(
        legacy,
        &legacy_sha,
        "unavailable",
        RETIRED_ENGINE,
        &font,
        &design,
        Some(&retired_build),
        Some(&"7".repeat(64)),
        3,
        Utc::now() - Duration::days(10),
    )
    .await?;
    fx.set_recovery(
        legacy,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "",
        Utc::now() - Duration::days(10),
    )
    .await?;
    let held = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(held.rendered + held.skipped + held.failed, 0, "{held:?}");
    let kept = fx.artifact(legacy).await?.ok_or("legacy row missing")?;
    assert_eq!(kept.state, "unavailable");
    assert_eq!(kept.attempts, 3);
    assert_eq!(kept.recovery_generation, 0);
    assert!(docker_calls().is_empty());

    let (peer, peer_sha) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    fx.seed_artifact(
        peer,
        &peer_sha,
        "ready",
        RETIRED_ENGINE,
        &font,
        &design,
        Some(&retired_build),
        Some(&"8".repeat(64)),
        1,
        Utc::now(),
    )
    .await?;
    let gate = std::env::var("MOTION_TEST_DOCKER_GATE")?;
    std::fs::write(&gate, "1")?;
    let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 50).await?;
    assert_eq!(report.rendered, 1, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    let ready = fx.artifact(legacy).await?.ok_or("legacy row missing")?;
    assert_eq!(ready.state, "ready");
    assert_eq!(ready.attempts, 1);
    assert_eq!(ready.recovery_generation, 1);
    assert_eq!(ready.engine_fingerprint, RETIRED_ENGINE);
    Ok(())
}

#[path = "motion_identity_fairness.rs"]
mod fairness;
