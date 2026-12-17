//! N12: pre-0087 pilot histogram rows stay in the legacy namespace and never mix with the exact
//! 0079 edge set. Uses a throwaway database so the 0086 -> 0087 upgrade is genuinely exercised.

use std::error::Error;
use std::sync::Arc;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::http::{Method, StatusCode};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use uuid::Uuid;

use crate::common::{call_optional, pg_urls};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
type LegacyRow = (Vec<i64>, i64, i64, i64, String, DateTime<Utc>);
type CurrentRow = (Vec<i64>, i64, i64, i64);
type ReadRow = (NaiveDate, String, String, Vec<i64>, i64, i64, i64);

const TEST_NAME: &str = "legacy_histograms_do_not_mix_edges";

struct Seeded {
    admin_token: String,
    member_token: String,
    unlisted_token: String,
}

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

fn error_code(value: &Value) -> &str {
    value
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("")
}

async fn call_json(
    app: &Router,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> TestResult<(StatusCode, Value)> {
    let response = call_optional(app, method, path, token, body).await?;
    let status = response.status();
    let bytes = response.into_body().collect().await?.to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, value))
}

async fn post_samples(app: &Router, token: &str, body: Value) -> TestResult<StatusCode> {
    let (status, value) = call_json(
        app,
        Method::POST,
        "/v1/telemetry/motion",
        Some(token),
        Some(body),
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{value}");
    Ok(status)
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

async fn seed_identity(migrator: &DbPool, app: &DbPool, admin_user: UserId) -> TestResult<Seeded> {
    let tenant = TenantId::new();
    let member = UserId::new();
    let unlisted_admin = UserId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Pilot Legacy')")
        .bind(tenant.as_uuid())
        .bind(format!("pilot-legacy-{}", tenant.as_uuid().simple()))
        .execute(migrator.raw_pool())
        .await?;
    for (user, label) in [
        (admin_user, "Staff"),
        (member, "Member"),
        (unlisted_admin, "Unlisted"),
    ] {
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
            .bind(user.as_uuid())
            .bind(format!(
                "pilot-legacy-{}-{}@test.local",
                label.to_lowercase(),
                user.as_uuid().simple()
            ))
            .bind(label)
            .execute(migrator.raw_pool())
            .await?;
    }
    for (user, role, perms) in [
        (admin_user, "admin", "ARRAY['*']"),
        (member, "member", "ARRAY['prism.view']"),
        (unlisted_admin, "admin_unlisted", "ARRAY['*']"),
    ] {
        let mut tx = migrator.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, $4, 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .bind(role)
        .execute(tx.conn())
        .await?;
        let role_id = Uuid::now_v7();
        let sql = format!(
            "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
             VALUES ($1, $2, $3, $4, {perms})"
        );
        sqlx::query(&sql)
            .bind(role_id)
            .bind(tenant.as_uuid())
            .bind(role)
            .bind(role)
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
    let admin_token =
        SessionService::issue_bearer_session(app, tenant, admin_user, ClientKind::Mobile, "a")
            .await?
            .access_token;
    let member_token =
        SessionService::issue_bearer_session(app, tenant, member, ClientKind::Mobile, "m")
            .await?
            .access_token;
    let unlisted_token =
        SessionService::issue_bearer_session(app, tenant, unlisted_admin, ClientKind::Mobile, "u")
            .await?
            .access_token;
    Ok(Seeded {
        admin_token,
        member_token,
        unlisted_token,
    })
}

fn metric_row<'a>(page: &'a Value, metric: &str, device: &str) -> Option<&'a Value> {
    page.get("data").and_then(Value::as_array).and_then(|rows| {
        rows.iter().find(|row| {
            row.get("metric").and_then(Value::as_str) == Some(metric)
                && row.get("device").and_then(Value::as_str) == Some(device)
        })
    })
}

async fn run_child(admin_user: UserId) -> TestResult {
    let (migrator_url, app_url) = pg_urls().ok_or("missing database urls")?;
    let db_name = format!("n12_pilot_{}", Uuid::now_v7().simple());
    let admin_base = create_throwaway_db(&migrator_url, &db_name).await?;
    let outcome: TestResult = async {
        let migrator_db_url = replace_database(&migrator_url, &db_name)?;
        let app_db_url = replace_database(&app_url, &db_name)?;
        let maint_db_url = replace_database(
            &std::env::var("MAINTENANCE_DATABASE_URL")
                .ok()
                .filter(|url| !url.is_empty())
                .ok_or("missing MAINTENANCE_DATABASE_URL")?,
            &db_name,
        )?;
        let migrator = DbPool::connect(&migrator_db_url, 4).await?;
        migrator.migrate_up_to(86).await?;
        let has_namespace_before: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.columns \
             WHERE table_schema = 'public' AND table_name = 'motion_pilot_histograms' \
               AND column_name = 'bucket_namespace')",
        )
        .fetch_one(migrator.raw_pool())
        .await?;
        assert!(
            !has_namespace_before,
            "schema before 0087 must not have bucket_namespace"
        );

        let day = Utc::now().date_naive();
        let fixed = Utc
            .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
            .single()
            .ok_or("invalid fixed timestamp")?;
        let legacy_counts = buckets(&[(8, 9)]);
        sqlx::query(
            "INSERT INTO motion_pilot_histograms \
               (day, metric, dimension, bucket_counts, error_count, over_budget_count, \
                slow_frame_count, created_at, updated_at) \
             VALUES ($1, 'warm_seek', 'phone', $2, 42, 7, 3, $3, $3)",
        )
        .bind(day)
        .bind(&legacy_counts)
        .bind(fixed)
        .execute(migrator.raw_pool())
        .await?;
        let legacy_pin_counts = buckets(&[(7, 5), (8, 3)]);
        sqlx::query(
            "INSERT INTO motion_pilot_histograms \
               (day, metric, dimension, bucket_counts, error_count, over_budget_count, \
                slow_frame_count, created_at, updated_at) \
             VALUES ($1, 'pin_visible', 'desktop', $2, 11, 2, 1, $3, $3)",
        )
        .bind(day)
        .bind(&legacy_pin_counts)
        .bind(fixed)
        .execute(migrator.raw_pool())
        .await?;

        migrator.migrate().await?;
        let legacy: LegacyRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count, \
                    bucket_namespace, updated_at \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'phone' \
               AND bucket_namespace = 'legacy'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(legacy.0, legacy_counts, "legacy buckets must be preserved");
        assert_eq!((legacy.1, legacy.2, legacy.3), (42, 7, 3));
        assert_eq!(legacy.4, "legacy");
        assert_eq!(legacy.5, fixed, "legacy updated_at must not be touched");

        let app = DbPool::connect(&app_db_url, 16).await?;
        let maint = DbPool::connect(&maint_db_url, 16).await?;
        let seeded = seed_identity(&migrator, &app, admin_user).await?;
        let (router, _) = build_router_and_openapi(AppState {
            db: Some(app.clone()),
            ..AppState::default()
        });

        post_samples(
            &router,
            &seeded.admin_token,
            json!({"samples": [{
                "metric": "warm_seek", "valueMs": 122.0, "device": "phone"
            }]}),
        )
        .await?;

        let legacy_after: LegacyRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count, \
                    bucket_namespace, updated_at \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'phone' \
               AND bucket_namespace = 'legacy'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            legacy_after, legacy,
            "new writes must not mutate legacy rows"
        );
        let legacy_pin_after: LegacyRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count, \
                    bucket_namespace, updated_at \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'pin_visible' AND dimension = 'desktop' \
               AND bucket_namespace = 'legacy'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(legacy_pin_after.0, legacy_pin_counts);
        assert_eq!(
            (legacy_pin_after.1, legacy_pin_after.2, legacy_pin_after.3),
            (11, 2, 1)
        );
        assert_eq!(legacy_pin_after.5, fixed);

        let current: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'phone' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(current, (buckets(&[(9, 1)]), 0, 0, 0));

        let read_rows: Vec<ReadRow> = sqlx::query_as(
            "SELECT day, metric, dimension, bucket_counts, error_count, \
                    over_budget_count, slow_frame_count \
             FROM read_motion_pilot_histograms($1, $1)",
        )
        .bind(day)
        .fetch_all(app.raw_pool())
        .await?;
        assert_eq!(read_rows.len(), 1, "only the current namespace is read");
        let read_row = read_rows.first().ok_or("missing current read row")?;
        assert_eq!(read_row.1, "warm_seek");
        assert_eq!(read_row.3, buckets(&[(9, 1)]));
        assert_eq!((read_row.4, read_row.5, read_row.6), (0, 0, 0));

        let scorecard = format!("/v1/admin/motion/scorecard?from={day}&to={day}");
        let (status, page) = call_json(
            &router,
            Method::GET,
            &scorecard,
            Some(&seeded.admin_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let row = metric_row(&page, "warm_seek", "phone").ok_or("missing current scorecard row")?;
        assert_eq!(row.get("count").and_then(Value::as_i64), Some(1), "{row}");
        assert_eq!(row.get("errors").and_then(Value::as_i64), Some(0), "{row}");
        assert_eq!(
            row.get("overBudgetCount").and_then(Value::as_i64),
            Some(0),
            "{row}"
        );
        assert_eq!(
            row.get("slowFrameCount").and_then(Value::as_i64),
            Some(0),
            "{row}"
        );
        assert_eq!(row.get("p50").and_then(Value::as_u64), Some(150), "{row}");
        assert_eq!(row.get("p95").and_then(Value::as_u64), Some(150), "{row}");
        assert!(
            metric_row(&page, "pin_visible", "desktop").is_none(),
            "legacy-only row must not be mislabeled as current: {page}"
        );

        for (label, token, expected) in [
            (
                "member",
                seeded.member_token.as_str(),
                StatusCode::NOT_FOUND,
            ),
            (
                "unlisted admin",
                seeded.unlisted_token.as_str(),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let (status, denied) =
                call_json(&router, Method::GET, &scorecard, Some(token), None).await?;
            assert_eq!(status, expected, "{label}: {denied}");
            assert_eq!(error_code(&denied), "not_found", "{label}");
            assert!(
                !denied.to_string().contains("warm_seek"),
                "{label} leaked rows: {denied}"
            );
        }
        let (status, unauth) = call_json(&router, Method::GET, &scorecard, None, None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{unauth}");

        let app_select = sqlx::query("SELECT 1 FROM motion_pilot_histograms LIMIT 1")
            .execute(app.raw_pool())
            .await;
        assert!(
            app_select.is_err(),
            "rantai_app must not read the table directly"
        );
        let app_worker = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_queue_ms'], \
             ARRAY['proof720'], ARRAY[0], ARRAY[1], ARRAY[0])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            app_worker.is_err(),
            "rantai_app must not call the worker writer"
        );
        let app_worker_metric = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['export_render_ms'], \
             ARRAY['delivery1080'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            app_worker_metric.is_err(),
            "client writer accepted a worker metric"
        );
        let app_worker_dimension = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['first_preview'], \
             ARRAY['proof720'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            app_worker_dimension.is_err(),
            "client writer accepted a worker dimension"
        );
        let app_slow_other = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['pin_visible'], \
             ARRAY['desktop'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[1])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            app_slow_other.is_err(),
            "slow-frame counter accepted a non-live metric"
        );
        {
            let maint_insert = sqlx::query(
                "INSERT INTO motion_pilot_histograms \
                   (day, metric, dimension, bucket_namespace, bucket_counts) \
                 VALUES ($1, 'first_preview', 'desktop', 'current', \
                         array_fill(0::bigint, ARRAY[24]))",
            )
            .bind(day)
            .execute(maint.raw_pool())
            .await;
            assert!(
                maint_insert.is_err(),
                "rantai_maintenance must not write the table"
            );
            let maint_client = sqlx::query(
                "SELECT record_motion_pilot_client_samples($1, ARRAY['first_preview'], \
                 ARRAY['desktop'], ARRAY[0], ARRAY[1])",
            )
            .bind(day)
            .execute(maint.raw_pool())
            .await;
            assert!(
                maint_client.is_err(),
                "maintenance must not call the client writer"
            );
            let maint_read = sqlx::query("SELECT * FROM read_motion_pilot_histograms($1, $2)")
                .bind(day)
                .bind(day)
                .execute(maint.raw_pool())
                .await;
            assert!(
                maint_read.is_err(),
                "maintenance must not call the scorecard reader"
            );
            let maint_client_metric = sqlx::query(
                "SELECT record_motion_pilot_worker_histograms($1, ARRAY['first_preview'], \
                 ARRAY['desktop'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0])",
            )
            .bind(day)
            .execute(maint.raw_pool())
            .await;
            assert!(
                maint_client_metric.is_err(),
                "worker writer accepted a client metric"
            );
            let maint_client_dimension = sqlx::query(
                "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_render_ms'], \
                 ARRAY['desktop'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0])",
            )
            .bind(day)
            .execute(maint.raw_pool())
            .await;
            assert!(
                maint_client_dimension.is_err(),
                "worker writer accepted a client dimension"
            );
            let worker_ok = sqlx::query(
                "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_render_ms'], \
                 ARRAY['delivery1080'], ARRAY[22], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0])",
            )
            .bind(day)
            .execute(maint.raw_pool())
            .await;
            assert!(
                worker_ok.is_ok(),
                "worker writer positive control: {worker_ok:?}"
            );
        }

        // Post-upgrade legacy overloads keep their old-edge bucket indices and must stay out of
        // current observations and frozen pre-0087 rows.
        let current_desktop = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[1], ARRAY[0], ARRAY[0])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            current_desktop.is_ok(),
            "current client 7-arg positive control: {current_desktop:?}"
        );
        let legacy_desktop = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[2])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            legacy_desktop.is_ok(),
            "legacy client 5-arg positive control: {legacy_desktop:?}"
        );
        let legacy_frozen_key = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
             ARRAY['phone'], ARRAY[8], ARRAY[1])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            legacy_frozen_key.is_ok(),
            "legacy client frozen-key positive control: {legacy_frozen_key:?}"
        );
        let legacy_only = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['compare_toggle'], \
             ARRAY['desktop'], ARRAY[0], ARRAY[1])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            legacy_only.is_ok(),
            "legacy client old-writer-only positive control: {legacy_only:?}"
        );
        let legacy_worker = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_render_ms'], \
             ARRAY['delivery1080'], ARRAY[22], ARRAY[2], ARRAY[1])",
        )
        .bind(day)
        .execute(maint.raw_pool())
        .await;
        assert!(
            legacy_worker.is_ok(),
            "legacy worker 6-arg positive control: {legacy_worker:?}"
        );

        let legacy_client_pair = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['export_render_ms'], \
             ARRAY['delivery1080'], ARRAY[22], ARRAY[1])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            legacy_client_pair.is_err(),
            "legacy client writer accepted a worker pair"
        );
        let legacy_worker_pair = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['first_preview'], \
             ARRAY['desktop'], ARRAY[0], ARRAY[1], ARRAY[0])",
        )
        .bind(day)
        .execute(maint.raw_pool())
        .await;
        assert!(
            legacy_worker_pair.is_err(),
            "legacy worker writer accepted a client pair"
        );
        let app_worker_current = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_queue_ms'], \
             ARRAY['proof720'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0])",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            app_worker_current.is_err(),
            "rantai_app must not call the current worker writer"
        );
        let maint_client_current = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['first_preview'], \
             ARRAY['desktop'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0])",
        )
        .bind(day)
        .execute(maint.raw_pool())
        .await;
        assert!(
            maint_client_current.is_err(),
            "rantai_maintenance must not call the current client writer"
        );

        let owner_internal = sqlx::query(
            "SELECT motion_pilot_record_batch_into('current', $1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[0], ARRAY[0], ARRAY[0], ARRAY[0], 'client')",
        )
        .bind(day)
        .execute(migrator.raw_pool())
        .await;
        assert!(
            owner_internal.is_ok(),
            "owner namespace writer positive control: {owner_internal:?}"
        );
        let app_forge = sqlx::query(
            "SELECT motion_pilot_record_batch_into('current', $1, ARRAY['warm_seek'], \
             ARRAY['desktop'], ARRAY[8], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0], 'client')",
        )
        .bind(day)
        .execute(app.raw_pool())
        .await;
        assert!(
            app_forge.is_err(),
            "rantai_app must not call the namespace writer"
        );
        let maint_forge = sqlx::query(
            "SELECT motion_pilot_record_batch_into('legacy_writer', $1, \
             ARRAY['export_render_ms'], ARRAY['delivery1080'], ARRAY[22], ARRAY[1], \
             ARRAY[0], ARRAY[0], ARRAY[0], 'worker')",
        )
        .bind(day)
        .execute(maint.raw_pool())
        .await;
        assert!(
            maint_forge.is_err(),
            "rantai_maintenance must not call the namespace writer"
        );

        let legacy_writer_desktop: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(legacy_writer_desktop, (buckets(&[(8, 2)]), 0, 0, 0));
        let legacy_writer_frozen_key: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'phone' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(legacy_writer_frozen_key, (buckets(&[(8, 1)]), 0, 0, 0));
        let legacy_writer_worker: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080' \
               AND bucket_namespace = 'legacy_writer'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(legacy_writer_worker, (buckets(&[(22, 2)]), 1, 0, 0));
        let current_desktop_row: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'desktop' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            current_desktop_row,
            (buckets(&[(8, 1)]), 0, 0, 0),
            "legacy 5-arg write must not leak into current"
        );
        let current_worker_row: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            current_worker_row,
            (buckets(&[(22, 1)]), 0, 0, 0),
            "legacy 6-arg write must not leak into current"
        );
        let legacy_after_legacy: LegacyRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count, \
                    bucket_namespace, updated_at \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'phone' \
               AND bucket_namespace = 'legacy'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            legacy_after_legacy, legacy,
            "legacy overloads must not mutate frozen pre-0087 rows"
        );

        let repro_rows: Vec<ReadRow> = sqlx::query_as(
            "SELECT day, metric, dimension, bucket_counts, error_count, \
                    over_budget_count, slow_frame_count \
             FROM read_motion_pilot_histograms($1, $1)",
        )
        .bind(day)
        .fetch_all(app.raw_pool())
        .await?;
        assert_eq!(repro_rows.len(), 3, "only current rows are readable");
        let find_row = |metric: &str, dimension: &str| {
            repro_rows
                .iter()
                .find(|row| row.1 == metric && row.2 == dimension)
        };
        let desktop_read = find_row("warm_seek", "desktop").ok_or("missing current desktop")?;
        assert_eq!(desktop_read.3, buckets(&[(8, 1)]));
        assert_eq!((desktop_read.4, desktop_read.5, desktop_read.6), (0, 0, 0));
        let worker_read =
            find_row("export_render_ms", "delivery1080").ok_or("missing current export row")?;
        assert_eq!(worker_read.3, buckets(&[(22, 1)]));
        assert_eq!((worker_read.4, worker_read.5, worker_read.6), (0, 0, 0));
        assert!(
            find_row("compare_toggle", "desktop").is_none(),
            "old-writer-only rows must not be read"
        );

        let barrier = Arc::new(Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let task_router = router.clone();
            let token = seeded.admin_token.clone();
            let task_barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                task_barrier.wait().await;
                let body = json!({"samples": [
                    {"metric": "warm_seek", "valueMs": 10.0, "device": "phone"},
                    {"metric": "warm_seek", "valueMs": 50.0, "device": "phone"},
                    {"metric": "warm_seek", "valueMs": 122.0, "device": "phone"},
                    {"metric": "warm_seek", "valueMs": 300.0, "device": "phone"},
                    {"metric": "warm_seek", "valueMs": 1000.0, "device": "phone"}
                ]});
                call_optional(
                    &task_router,
                    Method::POST,
                    "/v1/telemetry/motion",
                    Some(&token),
                    Some(body),
                )
                .await
                .map(|response| response.status())
                .map_err(|err| err.to_string())
            }));
        }
        for handle in handles {
            let status = handle
                .await
                .map_err(std::io::Error::other)?
                .map_err(std::io::Error::other)?;
            assert_eq!(status, StatusCode::NO_CONTENT);
        }

        let current_after: CurrentRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'phone' \
               AND bucket_namespace = 'current'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            current_after,
            (
                buckets(&[(1, 8), (5, 8), (9, 9), (12, 8), (16, 8)]),
                0,
                16,
                0
            ),
            "concurrent upserts must not lose increments"
        );
        let legacy_final: LegacyRow = sqlx::query_as(
            "SELECT bucket_counts, error_count, over_budget_count, slow_frame_count, \
                    bucket_namespace, updated_at \
             FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'warm_seek' AND dimension = 'phone' \
               AND bucket_namespace = 'legacy'",
        )
        .bind(day)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert_eq!(
            legacy_final, legacy,
            "concurrent writes must not touch legacy rows"
        );

        let (status, page) = call_json(
            &router,
            Method::GET,
            &scorecard,
            Some(&seeded.admin_token),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let row = metric_row(&page, "warm_seek", "phone").ok_or("missing aggregate row")?;
        assert_eq!(row.get("count").and_then(Value::as_i64), Some(41), "{row}");
        assert_eq!(
            row.get("overBudgetCount").and_then(Value::as_i64),
            Some(16),
            "{row}"
        );
        assert_eq!(
            row.get("slowFrameCount").and_then(Value::as_i64),
            Some(0),
            "{row}"
        );
        assert_eq!(row.get("p95").and_then(Value::as_u64), Some(1000), "{row}");
        let export_row = metric_row(&page, "export_render_ms", "delivery1080")
            .ok_or("missing worker export row")?;
        assert_eq!(
            export_row.get("count").and_then(Value::as_i64),
            Some(1),
            "{export_row}"
        );
        assert_eq!(
            export_row.get("errors").and_then(Value::as_i64),
            Some(0),
            "{export_row}"
        );
        assert_eq!(
            export_row.get("overBudgetCount").and_then(Value::as_i64),
            Some(0),
            "{export_row}"
        );
        assert_eq!(
            export_row.get("slowFrameCount").and_then(Value::as_i64),
            Some(0),
            "{export_row}"
        );
        assert_eq!(
            export_row.get("p95").and_then(Value::as_u64),
            Some(90_000),
            "{export_row}"
        );
        let desktop_row =
            metric_row(&page, "warm_seek", "desktop").ok_or("missing current desktop row")?;
        assert_eq!(
            desktop_row.get("count").and_then(Value::as_i64),
            Some(1),
            "{desktop_row}"
        );
        assert_eq!(
            desktop_row.get("overBudgetCount").and_then(Value::as_i64),
            Some(0),
            "{desktop_row}"
        );
        assert_eq!(
            desktop_row.get("slowFrameCount").and_then(Value::as_i64),
            Some(0),
            "{desktop_row}"
        );
        assert_eq!(
            desktop_row.get("p50").and_then(Value::as_u64),
            Some(120),
            "{desktop_row}"
        );
        assert_eq!(
            desktop_row.get("p95").and_then(Value::as_u64),
            Some(120),
            "{desktop_row}"
        );
        assert!(
            metric_row(&page, "compare_toggle", "desktop").is_none(),
            "old-writer-only row must not appear in current scorecard: {page}"
        );
        Ok(())
    }
    .await;
    drop_throwaway_db(&admin_base, &db_name).await;
    admin_base.raw_pool().close().await;
    outcome
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_histograms_do_not_mix_edges() -> TestResult {
    if std::env::var("MOTION_PILOT_LEGACY_CHILD").ok().as_deref() == Some(TEST_NAME) {
        let admin = Uuid::parse_str(&std::env::var("MOTION_PILOT_LEGACY_ADMIN")?)?;
        return run_child(UserId::from_uuid(admin)).await;
    }
    if pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    }
    let admin = Uuid::now_v7();
    let exe = std::env::current_exe()?;
    let output = tokio::process::Command::new(exe)
        .args([TEST_NAME, "--nocapture"])
        .env("MOTION_PILOT_LEGACY_CHILD", TEST_NAME)
        .env("MOTION_PILOT_LEGACY_ADMIN", admin.to_string())
        .env("MOTION_SCORECARD_STAFF", admin.to_string())
        .output()
        .await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "legacy pilot child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(())
}
