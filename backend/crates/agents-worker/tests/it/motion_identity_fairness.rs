//! Bounded sweeps must reach restored cuts without overwriting concurrent repairs.

use super::*;
use agents_worker::motion::MotionSweepReport;

impl Fx {
    async fn exhausted_retired(
        &self,
        engine: &str,
        age_days: i64,
        key: &str,
    ) -> Result<Uuid, BoxError> {
        let body = scene();
        let (id, _) = self.create_prism(&body, engine).await?;
        self.set_recovery(
            id,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            key,
            Utc::now() - Duration::days(age_days),
        )
        .await?;
        Ok(id)
    }

    async fn sweep_while_locked_change(
        &self,
        prism_id: Uuid,
        change_sql: &str,
    ) -> Result<MotionSweepReport, BoxError> {
        let mut lock_tx = self.app.begin_tenant(self.tenant, None).await?;
        let locked: Option<Uuid> = sqlx::query_scalar(
            "SELECT prism_id FROM prism_motion_artifacts \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1 FOR UPDATE",
        )
        .bind(self.tenant.as_uuid())
        .bind(prism_id)
        .fetch_optional(lock_tx.conn())
        .await?;
        assert_eq!(locked, Some(prism_id), "locked artifact row missing");
        let (pool, store, tenant) = (self.maint.clone(), self.store.clone(), self.tenant);
        let sweep =
            tokio::spawn(async move { sweep_motion_tenant(&pool, &store, tenant, 1).await });
        let locker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(lock_tx.conn())
            .await?;
        let mut blocked = false;
        for _ in 0..500 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock' \
                   AND $1 = ANY(pg_blocking_pids(pid)) \
                   AND query LIKE 'UPDATE prism_motion_artifacts%'",
            )
            .bind(locker)
            .fetch_one(self.maint.raw_pool())
            .await?;
            if waiting >= 1 {
                blocked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            blocked,
            "sweep must block on the artifact conditional update"
        );
        sqlx::query(change_sql)
            .bind(self.tenant.as_uuid())
            .bind(prism_id)
            .execute(lock_tx.conn())
            .await?;
        lock_tx.commit().await?;
        Ok(sweep.await??)
    }

    async fn assert_positive_rearm(&self) -> Result<(), BoxError> {
        let positive = self
            .exhausted_retired(RETIRED_ENGINE, 30, "previously-unavailable")
            .await?;
        let before = docker_calls().len();
        let report = sweep_motion_tenant(&self.maint, &self.store, self.tenant, 1).await?;
        assert!(report.rendered >= 1, "{report:?}");
        assert_eq!(report.failed, 0, "{report:?}");
        let row = self
            .artifact(positive)
            .await?
            .ok_or("positive row missing")?;
        assert_eq!(row.state, "ready");
        assert_eq!(row.recovery_generation, 1);
        assert!(docker_calls().len() > before);
        Ok(())
    }
}

#[tokio::test]
async fn exhausted_cut_cannot_starve_later_restoration() -> Result<(), BoxError> {
    const NAME: &str = "exhausted_cut_cannot_starve_later_restoration";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-rearm-starve").await? else {
        return Ok(());
    };
    let body = scene();
    let (blocker, _) = fx.create_prism(&body, ROLLBACK_ENGINE).await?;
    let (recoverable, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let now = Utc::now();
    fx.set_recovery(
        blocker,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "previously-unavailable",
        now - Duration::days(10),
    )
    .await?;
    fx.set_recovery(
        recoverable,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "previously-unavailable",
        now - Duration::days(5),
    )
    .await?;
    let gate = std::env::var("MOTION_TEST_DOCKER_GATE")?;
    std::fs::write(&gate, "1")?;

    for _ in 0..4 {
        let report = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 1).await?;
        assert_eq!(report.failed, 0, "{report:?}");
    }
    let ready = fx
        .artifact(recoverable)
        .await?
        .ok_or("recoverable row missing")?;
    assert_eq!(
        ready.state, "ready",
        "four limited sweeps must rotate past the blocker and restore the later cut"
    );
    assert_eq!(ready.attempts, 1);
    assert_eq!(ready.recovery_generation, 1);
    assert_eq!(ready.engine_fingerprint, RETIRED_ENGINE);
    assert!(ready.poster_sha256.is_some());
    assert_eq!(
        ready.build_key.as_deref(),
        Some(empty_build(&body, RETIRED_ENGINE)?.as_str())
    );
    let blocked = fx.artifact(blocker).await?.ok_or("blocker row missing")?;
    assert_eq!(blocked.state, "unavailable");
    assert_eq!(blocked.attempts, 3);
    assert_eq!(blocked.recovery_generation, 0);
    assert_eq!(blocked.error_code.as_deref(), Some("sandbox_unavailable"));
    assert_eq!(blocked.recovery_key, "previously-unavailable");
    let calls = docker_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(
        calls
            .first()
            .is_some_and(|line| line.contains(&format!("repo/render@sha256:{}", "a".repeat(64))))
    );

    // Positive control: a bounded tick wide enough for both rows restores it immediately.
    let Some(control) = Fx::new("n09-rearm-starve-control").await? else {
        return Ok(());
    };
    let (control_blocker, _) = control.create_prism(&body, ROLLBACK_ENGINE).await?;
    let (control_recoverable, _) = control.create_prism(&body, RETIRED_ENGINE).await?;
    let now = Utc::now();
    control
        .set_recovery(
            control_blocker,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            "previously-unavailable",
            now - Duration::days(10),
        )
        .await?;
    control
        .set_recovery(
            control_recoverable,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            "previously-unavailable",
            now - Duration::days(5),
        )
        .await?;
    let before = docker_calls().len();
    let tick = sweep_motion_tenant(&control.maint, &control.store, control.tenant, 2).await?;
    assert_eq!(tick.rendered, 1, "{tick:?}");
    assert_eq!(tick.failed, 0, "{tick:?}");
    assert_eq!(
        control
            .artifact(control_recoverable)
            .await?
            .map(|row| row.state),
        Some("ready".to_owned())
    );
    assert_eq!(
        control
            .artifact(control_blocker)
            .await?
            .map(|row| row.state),
        Some("unavailable".to_owned())
    );
    assert_eq!(docker_calls().len(), before + 1);
    Ok(())
}

#[tokio::test]
async fn unchanged_errored_unrenderable_and_legacy_rows_rotate_fairly() -> Result<(), BoxError> {
    const NAME: &str = "unchanged_errored_unrenderable_and_legacy_rows_rotate_fairly";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let Some(fx) = Fx::new("n09-rearm-fair").await? else {
        return Ok(());
    };
    let body = scene();
    let image = format!("repo/render@sha256:{}", "a".repeat(64));
    let unchanged_key = format!("engine=image:{image};assets=none;peer=0");
    let now = Utc::now();
    let (blocker, _) = fx.create_prism(&body, ROLLBACK_ENGINE).await?;
    let (unchanged, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let (errored, _) = fx.create_prism(&body, "").await?;
    let (legacy, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    let (recoverable, _) = fx.create_prism(&body, RETIRED_ENGINE).await?;
    fx.set_recovery(
        blocker,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "previously-unavailable",
        now - Duration::days(50),
    )
    .await?;
    fx.set_recovery(
        unchanged,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        &unchanged_key,
        now - Duration::days(40),
    )
    .await?;
    fx.set_recovery(
        errored,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "previously-unavailable",
        now - Duration::days(30),
    )
    .await?;
    fx.set_recovery(
        legacy,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "",
        now - Duration::days(20),
    )
    .await?;
    fx.set_recovery(
        recoverable,
        "unavailable",
        Some("sandbox_unavailable"),
        3,
        "previously-unavailable",
        now - Duration::days(10),
    )
    .await?;
    let gate = std::env::var("MOTION_TEST_DOCKER_GATE")?;
    std::fs::write(&gate, "1")?;
    let before_blocker = fx.artifact(blocker).await?.ok_or("blocker missing")?;
    let before_unchanged = fx.artifact(unchanged).await?.ok_or("unchanged missing")?;
    let before_errored = fx.artifact(errored).await?.ok_or("errored missing")?;
    let before_legacy = fx.artifact(legacy).await?.ok_or("legacy missing")?;
    let before_recoverable = fx
        .artifact(recoverable)
        .await?
        .ok_or("recoverable missing")?;

    // Limit 1 checks only the oldest row, advancing even a not-renderable candidate.
    let one = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 1).await?;
    assert_eq!(one.rendered + one.skipped + one.failed, 0, "{one:?}");
    let blocker_after = fx.artifact(blocker).await?.ok_or("blocker missing")?;
    assert!(blocker_after.updated_at > before_blocker.updated_at);
    assert_eq!(blocker_after.state, "unavailable");
    assert_eq!(blocker_after.attempts, 3);
    assert_eq!(blocker_after.recovery_generation, 0);
    assert_eq!(
        fx.artifact(unchanged).await?.map(|row| row.updated_at),
        Some(before_unchanged.updated_at)
    );
    assert_eq!(
        fx.artifact(recoverable).await?.map(|row| row.updated_at),
        Some(before_recoverable.updated_at)
    );

    // The unchanged-key row does not re-arm or grow attempts, but still moves behind the queue.
    let two = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 1).await?;
    assert_eq!(two.rendered + two.skipped + two.failed, 0, "{two:?}");
    let unchanged_after = fx.artifact(unchanged).await?.ok_or("unchanged missing")?;
    assert!(unchanged_after.updated_at > before_unchanged.updated_at);
    assert_eq!(unchanged_after.state, "unavailable");
    assert_eq!(unchanged_after.attempts, 3);
    assert_eq!(unchanged_after.recovery_generation, 0);
    assert_eq!(unchanged_after.recovery_key, unchanged_key);
    assert_eq!(
        fx.artifact(errored).await?.map(|row| row.updated_at),
        Some(before_errored.updated_at)
    );

    // An availability error is also inspected once and rotated rather than rechecked forever.
    let three = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 1).await?;
    assert_eq!(
        three.rendered + three.skipped + three.failed,
        0,
        "{three:?}"
    );
    let errored_after = fx.artifact(errored).await?.ok_or("errored missing")?;
    assert!(errored_after.updated_at > before_errored.updated_at);
    assert_eq!(errored_after.state, "unavailable");
    assert_eq!(errored_after.attempts, 3);
    assert_eq!(errored_after.recovery_generation, 0);
    assert_eq!(
        errored_after.error_code.as_deref(),
        Some("sandbox_unavailable")
    );
    assert_eq!(
        fx.artifact(legacy).await?.map(|row| row.updated_at),
        Some(before_legacy.updated_at)
    );

    // A legacy empty-key row without a peer baseline advances too.
    let four = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 1).await?;
    assert_eq!(four.rendered + four.skipped + four.failed, 0, "{four:?}");
    let legacy_after = fx.artifact(legacy).await?.ok_or("legacy missing")?;
    assert!(legacy_after.updated_at > before_legacy.updated_at);
    assert_eq!(legacy_after.state, "unavailable");
    assert_eq!(legacy_after.attempts, 3);
    assert_eq!(legacy_after.recovery_generation, 0);
    assert_eq!(legacy_after.recovery_key, "");
    assert_eq!(
        fx.artifact(recoverable).await?.map(|row| row.state),
        Some("unavailable".to_owned())
    );

    let five = sweep_motion_tenant(&fx.maint, &fx.store, fx.tenant, 1).await?;
    assert_eq!(five.rendered, 1, "{five:?}");
    assert_eq!(five.failed, 0, "{five:?}");
    let ready = fx
        .artifact(recoverable)
        .await?
        .ok_or("recoverable missing")?;
    assert_eq!(ready.state, "ready");
    assert_eq!(ready.attempts, 1);
    assert_eq!(ready.recovery_generation, 1);
    assert_eq!(ready.engine_fingerprint, RETIRED_ENGINE);
    assert_eq!(docker_calls().len(), 1);

    // Positive control: one bounded tick wide enough for all rows advances every candidate.
    let Some(control) = Fx::new("n09-rearm-fair-control").await? else {
        return Ok(());
    };
    let (c_blocker, _) = control.create_prism(&body, ROLLBACK_ENGINE).await?;
    let (c_unchanged, _) = control.create_prism(&body, RETIRED_ENGINE).await?;
    let (c_errored, _) = control.create_prism(&body, "").await?;
    let (c_legacy, _) = control.create_prism(&body, RETIRED_ENGINE).await?;
    let (c_recoverable, _) = control.create_prism(&body, RETIRED_ENGINE).await?;
    let now = Utc::now();
    control
        .set_recovery(
            c_blocker,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            "previously-unavailable",
            now - Duration::days(50),
        )
        .await?;
    control
        .set_recovery(
            c_unchanged,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            &unchanged_key,
            now - Duration::days(40),
        )
        .await?;
    control
        .set_recovery(
            c_errored,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            "previously-unavailable",
            now - Duration::days(30),
        )
        .await?;
    control
        .set_recovery(
            c_legacy,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            "",
            now - Duration::days(20),
        )
        .await?;
    control
        .set_recovery(
            c_recoverable,
            "unavailable",
            Some("sandbox_unavailable"),
            3,
            "previously-unavailable",
            now - Duration::days(10),
        )
        .await?;
    let before = docker_calls().len();
    let wide = sweep_motion_tenant(&control.maint, &control.store, control.tenant, 5).await?;
    assert_eq!(wide.rendered, 1, "{wide:?}");
    assert_eq!(wide.failed, 0, "{wide:?}");
    assert_eq!(
        control.artifact(c_recoverable).await?.map(|row| row.state),
        Some("ready".to_owned())
    );
    for id in [c_blocker, c_unchanged, c_errored, c_legacy] {
        let row = control.artifact(id).await?.ok_or("control row missing")?;
        assert_eq!(row.state, "unavailable");
        assert_eq!(row.attempts, 3);
        assert_eq!(row.recovery_generation, 0);
    }
    assert_eq!(docker_calls().len(), before + 1);
    Ok(())
}

#[tokio::test]
async fn stale_rearm_never_clobbers_ready_or_changed_rows() -> Result<(), BoxError> {
    const NAME: &str = "stale_rearm_never_clobbers_ready_or_changed_rows";
    if !enter_child(NAME, "map").await? {
        return Ok(());
    }
    let gate = std::env::var("MOTION_TEST_DOCKER_GATE")?;
    std::fs::write(&gate, "1")?;

    // True re-arm versus ready race: the concurrent writer publishes proof before the blocked
    // stale re-arm evaluates its conditional update.
    {
        let Some(fx) = Fx::new("n09-race-ready").await? else {
            return Ok(());
        };
        let id = fx
            .exhausted_retired(RETIRED_ENGINE, 10, "previously-unavailable")
            .await?;
        let before = fx.artifact(id).await?.ok_or("race row missing")?;
        let poster = "d".repeat(64);
        let build = "e".repeat(64);
        let change = format!(
            "UPDATE prism_motion_artifacts \
             SET state = 'ready', poster_sha256 = '{poster}', poster_width = 1280, \
                 poster_height = 720, build_key = '{build}' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1"
        );
        let calls = docker_calls().len();
        let report = fx.sweep_while_locked_change(id, &change).await?;
        assert_eq!(
            report.rendered + report.skipped + report.failed,
            0,
            "{report:?}"
        );
        let after = fx.artifact(id).await?.ok_or("race row missing")?;
        assert_eq!(after.state, "ready");
        assert_eq!(after.attempts, before.attempts);
        assert_eq!(after.error_code, before.error_code);
        assert_eq!(after.recovery_key, before.recovery_key);
        assert_eq!(after.recovery_generation, before.recovery_generation);
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(after.poster_sha256.as_deref(), Some(poster.as_str()));
        assert_eq!(after.build_key.as_deref(), Some(build.as_str()));
        assert_eq!(docker_calls().len(), calls);
        fx.assert_positive_rearm().await?;
    }

    // The remaining stale-row guards are observed one field at a time.
    let cases = [
        (
            "n09-race-attempts",
            "UPDATE prism_motion_artifacts SET attempts = 2 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            "attempts",
        ),
        (
            "n09-race-error",
            "UPDATE prism_motion_artifacts SET error_code = 'identity_unavailable' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            "error",
        ),
        (
            "n09-race-key",
            "UPDATE prism_motion_artifacts SET recovery_key = 'owner-rekeyed' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            "key",
        ),
        (
            "n09-race-generation",
            "UPDATE prism_motion_artifacts SET recovery_generation = 4 \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            "generation",
        ),
        (
            "n09-race-engine",
            "UPDATE prism_motion_artifacts \
             SET engine_fingerprint = 'motion-engine/changed-n' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            "engine",
        ),
        (
            "n09-race-updated",
            "UPDATE prism_motion_artifacts SET updated_at = updated_at + interval '1 day' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            "updated",
        ),
    ];
    for (suffix, change, kind) in cases {
        let Some(fx) = Fx::new(suffix).await? else {
            return Ok(());
        };
        let id = fx
            .exhausted_retired(RETIRED_ENGINE, 10, "previously-unavailable")
            .await?;
        let before = fx.artifact(id).await?.ok_or("race row missing")?;
        let calls = docker_calls().len();
        let report = fx.sweep_while_locked_change(id, change).await?;
        assert_eq!(
            report.rendered + report.skipped + report.failed,
            0,
            "{kind}: {report:?}"
        );
        let after = fx.artifact(id).await?.ok_or("race row missing")?;
        assert_eq!(after.state, "unavailable", "{kind}");
        match kind {
            "attempts" => {
                assert_eq!(after.attempts, 2);
                assert_eq!(after.error_code.as_deref(), Some("sandbox_unavailable"));
                assert_eq!(after.recovery_key, "previously-unavailable");
                assert_eq!(after.recovery_generation, 0);
                assert_eq!(after.engine_fingerprint, RETIRED_ENGINE);
                assert_eq!(after.updated_at, before.updated_at);
            }
            "error" => {
                assert_eq!(after.attempts, 3);
                assert_eq!(after.error_code.as_deref(), Some("identity_unavailable"));
                assert_eq!(after.recovery_key, "previously-unavailable");
                assert_eq!(after.recovery_generation, 0);
                assert_eq!(after.engine_fingerprint, RETIRED_ENGINE);
                assert_eq!(after.updated_at, before.updated_at);
            }
            "key" => {
                assert_eq!(after.attempts, 3);
                assert_eq!(after.error_code.as_deref(), Some("sandbox_unavailable"));
                assert_eq!(after.recovery_key, "owner-rekeyed");
                assert_eq!(after.recovery_generation, 0);
                assert_eq!(after.engine_fingerprint, RETIRED_ENGINE);
                assert_eq!(after.updated_at, before.updated_at);
            }
            "generation" => {
                assert_eq!(after.attempts, 3);
                assert_eq!(after.error_code.as_deref(), Some("sandbox_unavailable"));
                assert_eq!(after.recovery_key, "previously-unavailable");
                assert_eq!(after.recovery_generation, 4);
                assert_eq!(after.engine_fingerprint, RETIRED_ENGINE);
                assert_eq!(after.updated_at, before.updated_at);
            }
            "engine" => {
                assert_eq!(after.attempts, 3);
                assert_eq!(after.error_code.as_deref(), Some("sandbox_unavailable"));
                assert_eq!(after.recovery_key, "previously-unavailable");
                assert_eq!(after.recovery_generation, 0);
                assert_eq!(after.engine_fingerprint, "motion-engine/changed-n");
                assert_eq!(after.updated_at, before.updated_at);
            }
            "updated" => {
                assert_eq!(after.attempts, 3);
                assert_eq!(after.error_code.as_deref(), Some("sandbox_unavailable"));
                assert_eq!(after.recovery_key, "previously-unavailable");
                assert_eq!(after.recovery_generation, 0);
                assert_eq!(after.engine_fingerprint, RETIRED_ENGINE);
                assert_eq!(after.updated_at, before.updated_at + Duration::days(1));
            }
            other => return Err(format!("unknown case {other}").into()),
        }
        assert_eq!(docker_calls().len(), calls, "{kind}");
        fx.assert_positive_rearm().await?;
    }

    // The rotation update on an unrenderable row has the same optimistic snapshot guard.
    {
        let Some(fx) = Fx::new("n09-race-rotate").await? else {
            return Ok(());
        };
        let id = fx
            .exhausted_retired(ROLLBACK_ENGINE, 10, "previously-unavailable")
            .await?;
        let before = fx.artifact(id).await?.ok_or("rotation row missing")?;
        let report = fx
            .sweep_while_locked_change(
                id,
                "UPDATE prism_motion_artifacts \
                 SET updated_at = updated_at + interval '1 day' \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            )
            .await?;
        assert_eq!(
            report.rendered + report.skipped + report.failed,
            0,
            "{report:?}"
        );
        let after = fx.artifact(id).await?.ok_or("rotation row missing")?;
        assert_eq!(after.state, "unavailable");
        assert_eq!(after.attempts, 3);
        assert_eq!(after.recovery_generation, 0);
        assert_eq!(after.recovery_key, "previously-unavailable");
        assert_eq!(after.updated_at, before.updated_at + Duration::days(1));
        fx.assert_positive_rearm().await?;
    }
    Ok(())
}
