//! N12 follow-up: legacy pilot overloads stay positive after upgrade, write only to the
//! dedicated old-writer namespace, and keep that namespace and its counters exact under a
//! simultaneous barrier race with current-edge writers.

use std::error::Error;
use std::sync::Arc;

use agents_db::DbPool;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use tokio::sync::Barrier;
use uuid::Uuid;

use crate::common::pg_urls;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
type CurrentRow = (Vec<i64>, i64, i64, i64);
type LegacyRow = (Vec<i64>, i64, i64, i64, String, DateTime<Utc>);
type ReadRow = (NaiveDate, String, String, Vec<i64>, i64, i64, i64);

const POSITIVE_TEST: &str = "legacy_overloads_after_upgrade_stay_positive_and_isolated";
const RACE_TEST: &str = "legacy_mixed_writer_race_preserves_namespaces_and_counters";

fn replace_database(url: &str, db_name: &str) -> TestResult<String> {
    let (prefix, rest) = url.split_once("://").ok_or("invalid database url")?;
    let (before_query, query) = match rest.split_once('?') {
        Some((before, query)) => (before, Some(query)),
        None => (rest, None),
    };
    let (credentials_and_host, _) = before_query
        .rsplit_once('/')
        .ok_or("missing database path")?;
    let suffix = query.map(|q| format!("?{q}")).unwrap_or_default();
    Ok(format!(
        "{prefix}://{credentials_and_host}/{db_name}{suffix}"
    ))
}

fn admin_database_url(migrator_url: &str, db_name: &str) -> TestResult<String> {
    let (prefix, rest) = migrator_url
        .split_once("://")
        .ok_or("invalid MIGRATOR_DATABASE_URL")?;
    let (_, host_and_db) = rest.split_once('@').ok_or("missing credentials")?;
    let (host_port, _) = host_and_db.split_once('/').ok_or("missing db name")?;
    let password =
        std::env::var("POSTGRES_PASSWORD").unwrap_or_else(|_| "rantai_dev_password".to_owned());
    Ok(format!(
        "{prefix}://postgres:{password}@{host_port}/{db_name}"
    ))
}

fn buckets(entries: &[(usize, i64)]) -> Vec<i64> {
    let mut counts = vec![0_i64; 24];
    for (index, count) in entries {
        if let Some(slot) = counts.get_mut(*index) {
            *slot = *count;
        }
    }
    counts
}

async fn create_throwaway_db(migrator_url: &str, db_name: &str) -> TestResult<DbPool> {
    let admin_base_url = admin_database_url(migrator_url, "postgres")?;
    let admin_db_url = admin_database_url(migrator_url, db_name)?;
    let admin_base = DbPool::connect(&admin_base_url, 2).await?;
    sqlx::query(&format!(
        "CREATE DATABASE \"{db_name}\" OWNER rantai_migrator"
    ))
    .execute(admin_base.raw_pool())
    .await?;
    let db_admin = DbPool::connect(&admin_db_url, 2).await?;
    for stmt in [
        "CREATE EXTENSION IF NOT EXISTS vector",
        "CREATE EXTENSION IF NOT EXISTS pg_trgm",
        "CREATE EXTENSION IF NOT EXISTS pgcrypto",
        "GRANT ALL ON SCHEMA public TO rantai_migrator",
        "GRANT USAGE ON SCHEMA public TO rantai_app, rantai_maintenance",
    ] {
        sqlx::query(stmt).execute(db_admin.raw_pool()).await?;
    }
    db_admin.raw_pool().close().await;
    Ok(admin_base)
}

async fn drop_throwaway_db(admin_base: &DbPool, db_name: &str) {
    let _ = sqlx::query(&format!(
        "DROP DATABASE IF EXISTS \"{db_name}\" WITH (FORCE)"
    ))
    .execute(admin_base.raw_pool())
    .await;
}

async fn migrate_through_0090(db_name: &str, frozen_day: NaiveDate) -> TestResult<DbPool> {
    let (migrator_url, _) = pg_urls().ok_or("missing database urls")?;
    let migrator = DbPool::connect(&replace_database(&migrator_url, db_name)?, 4).await?;
    migrator.migrate_up_to(86).await?;
    let fixed = Utc
        .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
        .single()
        .ok_or("invalid fixed timestamp")?;
    sqlx::query(
        "INSERT INTO motion_pilot_histograms \
           (day, metric, dimension, bucket_counts, error_count, over_budget_count, \
            slow_frame_count, created_at, updated_at) \
         VALUES ($1, 'warm_seek', 'desktop', $2, 42, 7, 3, $3, $3)",
    )
    .bind(frozen_day)
    .bind(buckets(&[(8, 9)]))
    .bind(fixed)
    .execute(migrator.raw_pool())
    .await?;
    migrator.migrate().await?;
    Ok(migrator)
}

async fn connect_runtime(db_name: &str) -> TestResult<(DbPool, DbPool)> {
    let (_, app_url) = pg_urls().ok_or("missing database urls")?;
    let maint_url = std::env::var("MAINTENANCE_DATABASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
        .ok_or("missing MAINTENANCE_DATABASE_URL")?;
    let app = DbPool::connect(&replace_database(&app_url, db_name)?, 16).await?;
    let maint = DbPool::connect(&replace_database(&maint_url, db_name)?, 16).await?;
    Ok((app, maint))
}

async fn assert_frozen_legacy(migrator: &DbPool, day: NaiveDate) -> TestResult {
    let fixed = Utc
        .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
        .single()
        .ok_or("invalid fixed timestamp")?;
    let row: LegacyRow = sqlx::query_as(
        "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count, \
                bucket_namespace, updated_at \
         FROM motion_pilot_histograms \
         WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
           AND bucket_namespace = 'legacy'",
    )
    .bind(day)
    .fetch_one(migrator.raw_pool())
    .await?;
    assert_eq!(row.0, buckets(&[(8, 9)]));
    assert_eq!((row.1, row.2, row.3), (42, 7, 3));
    assert_eq!(row.4, "legacy");
    assert_eq!(row.5, fixed, "frozen legacy updated_at must not move");
    Ok(())
}

async fn run_positive_child() -> TestResult {
    let (migrator_url, _) = pg_urls().ok_or("missing database urls")?;
    let db_name = format!("n12_pilot_positive_{}", Uuid::now_v7().simple());
    let admin_base = create_throwaway_db(&migrator_url, &db_name).await?;
    let outcome: TestResult = async {
        let day = NaiveDate::from_ymd_opt(2026, 12, 16).ok_or("invalid day")?;
        let migrator = migrate_through_0090(&db_name, day).await?;
        let (app, maint) = connect_runtime(&db_name).await?;

        let app_legacy = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[2])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await?;
        assert_eq!(app_legacy.rows_affected(), 1);
        let maint_legacy = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_render_ms'], \
             ARRAY['delivery1080'], ARRAY[22], ARRAY[2], ARRAY[1])",
        )
        .bind(day)
        .execute(maint.raw_pool())
        .await?;
        assert_eq!(maint_legacy.rows_affected(), 1);

        let old_client: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(old_client, (buckets(&[(8, 2)]), 0, 0, 0));
        let old_worker: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(old_worker, (buckets(&[(22, 2)]), 1, 0, 0));

        let current_before: Vec<CurrentRow> = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms WHERE day = $1 AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_all(migrator.raw_pool())
        .await?;
        assert!(
            current_before.is_empty(),
            "legacy writes must not create current rows"
        );
        await_assert_frozen(&migrator, day).await?;

        let app_current = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[1], ARRAY[1], ARRAY[0])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await?;
        assert_eq!(app_current.rows_affected(), 1);
        let maint_current = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_render_ms'], \
             ARRAY['delivery1080'], ARRAY[22], ARRAY[1], ARRAY[1], ARRAY[1], ARRAY[0])",
        )
        .bind(day)
        .execute(maint.raw_pool())
        .await?;
        assert_eq!(maint_current.rows_affected(), 1);

        let current_client: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(current_client, (buckets(&[(8, 1)]), 0, 1, 0));
        let current_worker: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(current_worker, (buckets(&[(22, 1)]), 1, 1, 0));
        let old_client_after: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            old_client_after, old_client,
            "current write must not touch old-writer row"
        );
        let old_worker_after: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            old_worker_after, old_worker,
            "current write must not touch old-writer row"
        );
        await_assert_frozen(&migrator, day).await?;

        let read_rows: Vec<ReadRow> = sqlx::query_as(
            "SELECT day, metric, dimension, bucket_counts, error_count, \
                    over_budget_count, slow_frame_count \
             FROM read_motion_pilot_histograms($1, $1)",
        )
        .bind(day)
        .fetch_all(app.raw_pool())
        .await?;
        assert_eq!(read_rows.len(), 2, "only current observations are readable");
        let read_client = read_rows
            .iter()
            .find(|row| row.1 == "warm_seek" && row.2 == "desktop")
            .ok_or("missing current client read row")?;
        assert_eq!(read_client.3, buckets(&[(8, 1)]));
        assert_eq!(read_client.4, 0);
        assert_eq!(read_client.5, 1);
        let read_worker = read_rows
            .iter()
            .find(|row| row.1 == "export_render_ms" && row.2 == "delivery1080")
            .ok_or("missing current worker read row")?;
        assert_eq!(read_worker.3, buckets(&[(22, 1)]));

        let app_forge = sqlx::query(
            "SELECT motion_pilot_record_batch_into('current', $1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0], 'client')",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(app_forge.is_err(), "app must not forge a namespace");
        let maint_forge = sqlx::query(
            "SELECT motion_pilot_record_batch_into('legacy', $1, \
             ARRAY['export_render_ms'], ARRAY['delivery1080'], ARRAY[22], ARRAY[1], \
             ARRAY[0], ARRAY[0], ARRAY[0], 'worker')",
        )
        .bind(day)
        .execute(maint.raw_pool())
        .await;
        assert!(
            maint_forge.is_err(),
            "maintenance must not forge a namespace"
        );
        let owner_frozen_forge = sqlx::query(
            "SELECT motion_pilot_record_batch_into('legacy', $1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0], 'client')",
        )
        .bind(day)
        .execute(migrator.raw_pool())
        .await;
        assert!(
            owner_frozen_forge.is_err(),
            "namespace helper must reject frozen pre-0087 namespace"
        );
        Ok(())
    }
    .await;
    drop_throwaway_db(&admin_base, &db_name).await;
    admin_base.raw_pool().close().await;
    outcome
}

async fn await_assert_frozen(migrator: &DbPool, day: NaiveDate) -> TestResult {
    assert_frozen_legacy(migrator, day).await
}

async fn run_race_child() -> TestResult {
    let (migrator_url, _) = pg_urls().ok_or("missing database urls")?;
    let db_name = format!("n12_pilot_race_{}", Uuid::now_v7().simple());
    let admin_base = create_throwaway_db(&migrator_url, &db_name).await?;
    let outcome: TestResult = async {
        let day = NaiveDate::from_ymd_opt(2026, 12, 16).ok_or("invalid day")?;
        let migrator = migrate_through_0090(&db_name, day).await?;
        let (app, maint) = connect_runtime(&db_name).await?;

        let barrier = Arc::new(Barrier::new(12));
        let mut handles = Vec::new();
        for _ in 0..3 {
            let pool = app.clone();
            let wait = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                wait.wait().await;
                sqlx::query(
                    "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
                     ARRAY['desktop'], ARRAY[8], ARRAY[1], ARRAY[1], ARRAY[0])",
                )
                .bind(day)
                .execute(pool.raw_pool())
                .await
                .map(|_| ())
                .map_err(|err| err.to_string())
            }));
            let pool = app.clone();
            let wait = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                wait.wait().await;
                sqlx::query(
                    "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
                     ARRAY['desktop'], ARRAY[8], ARRAY[1])",
                )
                .bind(day)
                .execute(pool.raw_pool())
                .await
                .map(|_| ())
                .map_err(|err| err.to_string())
            }));
            let pool = maint.clone();
            let wait = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                wait.wait().await;
                sqlx::query(
                    "SELECT record_motion_pilot_worker_histograms($1, \
                     ARRAY['export_render_ms'], ARRAY['delivery1080'], ARRAY[22], \
                     ARRAY[1], ARRAY[1], ARRAY[1], ARRAY[0])",
                )
                .bind(day)
                .execute(pool.raw_pool())
                .await
                .map(|_| ())
                .map_err(|err| err.to_string())
            }));
            let pool = maint.clone();
            let wait = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                wait.wait().await;
                sqlx::query(
                    "SELECT record_motion_pilot_worker_histograms($1, \
                     ARRAY['export_render_ms'], ARRAY['delivery1080'], ARRAY[22], \
                     ARRAY[1], ARRAY[1])",
                )
                .bind(day)
                .execute(pool.raw_pool())
                .await
                .map(|_| ())
                .map_err(|err| err.to_string())
            }));
        }
        for handle in handles {
            handle
                .await
                .map_err(std::io::Error::other)?
                .map_err(std::io::Error::other)?;
        }

        let current_client: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            current_client,
            (buckets(&[(8, 3)]), 0, 3, 0),
            "current client increments and counters must not be lost"
        );
        let old_client: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            old_client,
            (buckets(&[(8, 3)]), 0, 0, 0),
            "legacy client increments must not be lost or mixed into current"
        );
        let current_worker: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            current_worker,
            (buckets(&[(22, 3)]), 3, 3, 0),
            "current worker increments and counters must not be lost"
        );
        let old_worker: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            old_worker,
            (buckets(&[(22, 3)]), 3, 0, 0),
            "legacy worker increments and counters must not be lost or mixed into current"
        );
        await_assert_frozen(&migrator, day).await?;

        let read_rows: Vec<ReadRow> = sqlx::query_as(
            "SELECT day, metric, dimension, bucket_counts, error_count, \
                    over_budget_count, slow_frame_count \
             FROM read_motion_pilot_histograms($1, $1)",
        )
        .bind(day)
        .fetch_all(app.raw_pool())
        .await?;
        assert_eq!(
            read_rows.len(),
            2,
            "race must leave exactly the current rows readable"
        );
        let read_client = read_rows
            .iter()
            .find(|row| row.1 == "warm_seek" && row.2 == "desktop")
            .ok_or("missing raced client row")?;
        assert_eq!(read_client.3, buckets(&[(8, 3)]));
        assert_eq!((read_client.4, read_client.5, read_client.6), (0, 3, 0));
        let read_worker = read_rows
            .iter()
            .find(|row| row.1 == "export_render_ms" && row.2 == "delivery1080")
            .ok_or("missing raced worker row")?;
        assert_eq!(read_worker.3, buckets(&[(22, 3)]));
        assert_eq!((read_worker.4, read_worker.5, read_worker.6), (3, 3, 0));
        Ok(())
    }
    .await;
    drop_throwaway_db(&admin_base, &db_name).await;
    admin_base.raw_pool().close().await;
    outcome
}

async fn run_isolated(test_name: &str, env_name: &str, was_isolated: bool) -> TestResult {
    if was_isolated {
        return if test_name == POSITIVE_TEST {
            run_positive_child().await
        } else {
            run_race_child().await
        };
    }
    if pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    }
    let exe = std::env::current_exe()?;
    let output = tokio::process::Command::new(exe)
        .args([test_name, "--nocapture"])
        .env(env_name, test_name)
        .output()
        .await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "legacy writer child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_overloads_after_upgrade_stay_positive_and_isolated() -> TestResult {
    let isolated = std::env::var("MOTION_PILOT_LEGACY_POSITIVE_CHILD")
        .ok()
        .as_deref()
        == Some(POSITIVE_TEST);
    run_isolated(
        POSITIVE_TEST,
        "MOTION_PILOT_LEGACY_POSITIVE_CHILD",
        isolated,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_mixed_writer_race_preserves_namespaces_and_counters() -> TestResult {
    let isolated = std::env::var("MOTION_PILOT_LEGACY_RACE_CHILD")
        .ok()
        .as_deref()
        == Some(RACE_TEST);
    run_isolated(RACE_TEST, "MOTION_PILOT_LEGACY_RACE_CHILD", isolated).await
}
