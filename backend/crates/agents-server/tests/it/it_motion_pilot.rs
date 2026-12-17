//! Milestone 6 content-free Motion instrumentation: sample validation, aggregation, admin
//! scorecard access, per-user limiter, and RLS/grants on the pilot histogram table.

use crate::common::{call_optional, pg_urls};

use std::error::Error;

use agents_auth::csrf::COOKIE_NAME;
use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use chrono::{Duration, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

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
) -> TestResult<(StatusCode, HeaderMap, Value)> {
    let response = call_optional(app, method, path, token, body).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await?.to_bytes();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, headers, value))
}

enum StaffList {
    SameAsAdmin,
    UnlistedAdmin,
    Unset,
}

async fn enter(test_name: &str, list: StaffList) -> TestResult<Option<Fx>> {
    if std::env::var("MOTION_PILOT_CHILD").ok().as_deref() == Some(test_name) {
        let admin = Uuid::parse_str(&std::env::var("MOTION_TEST_ADMIN_USER")?)?;
        return Fx::new(Some(UserId::from_uuid(admin))).await;
    }
    if pg_urls().is_none() {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    }
    let admin = Uuid::now_v7();
    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .args([test_name, "--nocapture"])
        .env("MOTION_PILOT_CHILD", test_name)
        .env("MOTION_TEST_ADMIN_USER", admin.to_string());
    match list {
        StaffList::SameAsAdmin => {
            command.env("MOTION_SCORECARD_STAFF", admin.to_string());
        }
        StaffList::UnlistedAdmin => {
            command.env("MOTION_SCORECARD_STAFF", Uuid::now_v7().to_string());
        }
        StaffList::Unset => {
            command.env_remove("MOTION_SCORECARD_STAFF");
        }
    }
    let output = command.output().await?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        output.status.success(),
        "motion pilot child failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    Ok(None)
}

struct Fx {
    app: Router,
    pool: DbPool,
    maint: Option<DbPool>,
    migrator: DbPool,
    tenant: TenantId,
    admin: UserId,
    member: UserId,
    rate_user: UserId,
    tok_admin: String,
    tok_member: String,
    tok_rate: String,
}

impl Fx {
    async fn new(admin_override: Option<UserId>) -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = pg_urls() else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 16).await?;
        let tenant = TenantId::new();
        let admin = admin_override.unwrap_or_default();
        let member = UserId::new();
        let rate_user = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Pilot A')")
            .bind(tenant.as_uuid())
            .bind(format!("pilot-{}", tenant.as_uuid().simple()))
            .execute(migrator.raw_pool())
            .await?;
        for (user, label) in [(admin, "Admin"), (member, "Member"), (rate_user, "Rate")] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(format!(
                    "pilot-{}-{}@motion-pilot.local",
                    label.to_lowercase(),
                    user.as_uuid().simple()
                ))
                .bind(label)
                .execute(migrator.raw_pool())
                .await?;
        }
        for (user, role, perms) in [
            (admin, "admin", "ARRAY['*']"),
            (member, "member", "ARRAY['prism.view']"),
            (rate_user, "rate", "ARRAY['prism.view']"),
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
        let tok_admin =
            SessionService::issue_bearer_session(&pool, tenant, admin, ClientKind::Mobile, "a")
                .await?
                .access_token;
        let tok_member =
            SessionService::issue_bearer_session(&pool, tenant, member, ClientKind::Mobile, "m")
                .await?
                .access_token;
        let tok_rate =
            SessionService::issue_bearer_session(&pool, tenant, rate_user, ClientKind::Mobile, "r")
                .await?
                .access_token;
        let maint = match std::env::var("MAINTENANCE_DATABASE_URL") {
            Ok(url) if !url.is_empty() => Some(DbPool::connect(&url, 4).await?),
            _ => None,
        };
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            maint,
            migrator,
            tenant,
            admin,
            member,
            rate_user,
            tok_admin,
            tok_member,
            tok_rate,
        }))
    }

    async fn post_samples(&self, token: &str, body: Value) -> TestResult<(StatusCode, Value)> {
        let response = call_optional(
            &self.app,
            Method::POST,
            "/v1/telemetry/motion",
            Some(token),
            Some(body),
        )
        .await?;
        let status = response.status();
        let bytes = response.into_body().collect().await?.to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }
}

fn sample(metric: &str, value_ms: f64, device: &str) -> Value {
    json!({"metric": metric, "valueMs": value_ms, "device": device})
}

#[tokio::test]
async fn motion_pilot_samples_scorecard_and_grants() -> TestResult {
    let Some(fx) = enter(
        "motion_pilot_samples_scorecard_and_grants",
        StaffList::SameAsAdmin,
    )
    .await?
    else {
        return Ok(());
    };
    let today = Utc::now().date_naive();
    let yesterday = today - Duration::days(1);
    // Keep this run's metrics isolated from earlier runs on a persistent test database.
    for (metric, dimension, day) in [
        ("warm_seek", "phone", today),
        ("warm_seek", "desktop", yesterday),
        ("warm_seek", "desktop", today),
        ("compare_toggle", "desktop", today),
        ("first_preview", "desktop", today),
        ("first_preview", "phone", today),
        ("pin_visible", "desktop", today),
        ("comment_ack", "desktop", today),
        ("live_frame", "desktop", today),
        ("export_render_ms", "delivery1080", today),
    ] {
        sqlx::query(
            "DELETE FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = $2 AND dimension = $3",
        )
        .bind(day)
        .bind(metric)
        .bind(dimension)
        .execute(fx.migrator.raw_pool())
        .await?;
    }

    // Authentication and CSRF: unauthenticated is 401; cookie mutation requires allowed Origin.
    let (status, denied) = fx
        .post_samples(
            "",
            json!({"samples": [sample("first_preview", 10.0, "desktop")]}),
        )
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{denied}");
    assert_eq!(error_code(&denied), "unauthenticated");
    let (_, cookie_token) =
        SessionService::issue_cookie_session(&fx.pool, fx.tenant, fx.admin, "web").await?;
    let cookie_body = json!({"samples": [sample("pin_visible", 10.0, "desktop")]});
    let bad_origin = Request::builder()
        .method(Method::POST)
        .uri("/v1/telemetry/motion")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_token}"))
        .header(header::ORIGIN, "https://evil.example")
        .body(Body::from(cookie_body.to_string()))?;
    let response = fx.app.clone().oneshot(bad_origin).await?;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let good_origin = Request::builder()
        .method(Method::POST)
        .uri("/v1/telemetry/motion")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_token}"))
        .header(header::ORIGIN, "http://localhost:5173")
        .body(Body::from(cookie_body.to_string()))?;
    let response = fx.app.clone().oneshot(good_origin).await?;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Validation: unknown metric/device/field, out-of-range values and over 50 samples are 400.
    let too_many: Vec<Value> = (0..51)
        .map(|_| sample("first_preview", 10.0, "desktop"))
        .collect();
    let invalid_bodies = [
        json!({"samples": too_many}),
        json!({"samples": [sample("first_preview", -1.0, "desktop")]}),
        json!({"samples": [sample("first_preview", 600_001.0, "desktop")]}),
        json!({"samples": [sample("unknown_metric", 10.0, "desktop")]}),
        json!({"samples": [sample("export_render_ms", 10.0, "desktop")]}),
        json!({"samples": [sample("first_preview", 10.0, "tablet")]}),
        json!({"samples": [{
            "metric": "first_preview", "valueMs": 10.0, "device": "desktop", "extra": 1
        }]}),
        json!({"samples": [], "extra": 1}),
    ];
    for body in invalid_bodies {
        let (status, value) = fx.post_samples(&fx.tok_admin, body.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {value}");
        assert_eq!(error_code(&value), "invalid_request");
    }

    // Valid samples become fixed buckets; scorecard returns p50/p95/count/errors.
    let (status, value) = fx
        .post_samples(
            &fx.tok_admin,
            json!({"samples": [
                sample("warm_seek", 10.0, "phone"),
                sample("warm_seek", 20.0, "phone"),
                sample("warm_seek", 100.0, "phone"),
                sample("warm_seek", 200.0, "phone"),
                sample("warm_seek", 300.0, "phone"),
            ]}),
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{value}");

    let scorecard = format!("/v1/admin/motion/scorecard?from={today}&to={today}");
    let (status, _, page) =
        call_json(&fx.app, Method::GET, &scorecard, Some(&fx.tok_admin), None).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let row = page
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter().find(|row| {
                row.get("metric").and_then(Value::as_str) == Some("warm_seek")
                    && row.get("device").and_then(Value::as_str) == Some("phone")
            })
        })
        .ok_or("missing warm_seek phone row")?;
    assert_eq!(row.get("count").and_then(Value::as_i64), Some(5), "{row}");
    assert_eq!(row.get("errors").and_then(Value::as_i64), Some(0), "{row}");
    assert_eq!(row.get("p50").and_then(Value::as_u64), Some(100), "{row}");
    assert_eq!(row.get("p95").and_then(Value::as_u64), Some(300), "{row}");
    assert_eq!(row.get("unit").and_then(Value::as_str), Some("ms"));

    // Staff-only scorecard: a non-staff member gets 404; invalid dates are 400.
    let (status, _, value) =
        call_json(&fx.app, Method::GET, &scorecard, Some(&fx.tok_member), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "not_found");
    for bad in [
        "/v1/admin/motion/scorecard?from=bad&to=2026-01-01".to_owned(),
        "/v1/admin/motion/scorecard?from=2026-01-02&to=2026-01-01".to_owned(),
    ] {
        let (status, _, value) =
            call_json(&fx.app, Method::GET, &bad, Some(&fx.tok_admin), None).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {value}");
    }

    // Date range filter: a row written for yesterday is returned only by a range containing it.
    sqlx::query(
        "SELECT record_motion_pilot_client_samples($1, ARRAY['warm_seek'], \
         ARRAY['desktop'], ARRAY[1], ARRAY[1], ARRAY[0], ARRAY[0])",
    )
    .bind(yesterday)
    .execute(fx.pool.raw_pool())
    .await?;
    for (from, to, expected) in [(yesterday, yesterday, 1_i64), (today, today, 0_i64)] {
        let uri = format!("/v1/admin/motion/scorecard?from={from}&to={to}");
        let (status, _, value) =
            call_json(&fx.app, Method::GET, &uri, Some(&fx.tok_admin), None).await?;
        assert_eq!(status, StatusCode::OK);
        let count = value
            .get("data")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter().find(|row| {
                    row.get("metric").and_then(Value::as_str) == Some("warm_seek")
                        && row.get("device").and_then(Value::as_str) == Some("desktop")
                })
            })
            .and_then(|row| row.get("count").and_then(Value::as_i64))
            .unwrap_or(0);
        assert_eq!(count, expected, "{from}..{to}: {value}");
    }

    // Exact budget edges, explicit over-budget counts and live slow-frame counts.
    let edge_rows = [
        ("first_preview", "desktop", 2000.0),
        ("first_preview", "phone", 4000.0),
        ("warm_seek", "desktop", 120.0),
        ("warm_seek", "phone", 250.0),
        ("pin_visible", "desktop", 100.0),
        ("compare_toggle", "desktop", 200.0),
        ("comment_ack", "desktop", 750.0),
        ("live_frame", "desktop", 25.0),
    ];
    for (metric, dimension, _) in edge_rows {
        sqlx::query(
            "DELETE FROM motion_pilot_histograms WHERE day = $1 AND metric = $2 AND dimension = $3",
        )
        .bind(today)
        .bind(metric)
        .bind(dimension)
        .execute(fx.migrator.raw_pool())
        .await?;
    }
    let scorecard = format!("/v1/admin/motion/scorecard?from={today}&to={today}");
    for (metric, dimension, threshold) in edge_rows {
        let (status, value) = fx
            .post_samples(
                &fx.tok_admin,
                json!({"samples": [sample(metric, threshold, dimension)]}),
            )
            .await?;
        assert_eq!(
            status,
            StatusCode::NO_CONTENT,
            "{metric}/{dimension}: {value}"
        );
    }
    let (status, _, page) =
        call_json(&fx.app, Method::GET, &scorecard, Some(&fx.tok_admin), None).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let row_for = |page: &Value, metric: &str, dimension: &str| {
        page.get("data")
            .and_then(Value::as_array)
            .and_then(|rows| {
                rows.iter().find(|row| {
                    row.get("metric").and_then(Value::as_str) == Some(metric)
                        && row.get("device").and_then(Value::as_str) == Some(dimension)
                })
            })
            .cloned()
            .unwrap_or(Value::Null)
    };
    for (metric, dimension, threshold) in edge_rows {
        let row = row_for(&page, metric, dimension);
        assert_eq!(
            row.get("p95").and_then(Value::as_u64),
            Some(u64::from(threshold as u32)),
            "{metric}/{dimension} p95 must equal the exact budget edge: {row}"
        );
        assert_eq!(
            row.get("overBudgetCount").and_then(Value::as_i64),
            Some(0),
            "{metric}/{dimension} exact threshold is not over budget: {row}"
        );
    }
    // One value strictly over each budget increments the explicit count.
    let over_samples: Vec<Value> = edge_rows
        .iter()
        .map(|(metric, dimension, threshold)| sample(metric, threshold + 1.0, dimension))
        .collect();
    let (status, value) = fx
        .post_samples(&fx.tok_admin, json!({"samples": over_samples}))
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{value}");
    let (status, _, page) =
        call_json(&fx.app, Method::GET, &scorecard, Some(&fx.tok_admin), None).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    for (metric, dimension, _) in edge_rows {
        let row = row_for(&page, metric, dimension);
        assert_eq!(
            row.get("overBudgetCount").and_then(Value::as_i64),
            Some(1),
            "{metric}/{dimension} over-budget count: {row}"
        );
    }
    // Slow-frame counter counts values strictly above 33.3 ms, including 33.4 and 40.0.
    let (status, value) = fx
        .post_samples(
            &fx.tok_admin,
            json!({"samples": [
                sample("live_frame", 33.0, "desktop"),
                sample("live_frame", 33.3, "desktop"),
                sample("live_frame", 33.4, "desktop"),
                sample("live_frame", 40.0, "desktop"),
            ]}),
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{value}");
    let (status, _, page) =
        call_json(&fx.app, Method::GET, &scorecard, Some(&fx.tok_admin), None).await?;
    assert_eq!(status, StatusCode::OK, "{page}");
    let live_row = row_for(&page, "live_frame", "desktop");
    assert_eq!(
        live_row.get("slowFrameCount").and_then(Value::as_i64),
        Some(2),
        "{live_row}"
    );
    assert_eq!(
        live_row.get("overBudgetCount").and_then(Value::as_i64),
        Some(5),
        "25ms live budget exceeded by all five over-budget samples: {live_row}"
    );

    // Each SECURITY DEFINER writer rejects the other namespace's metric/dimension pairs.
    let app_worker_metric = sqlx::query(
        "SELECT record_motion_pilot_client_samples($1, ARRAY['export_render_ms'], \
         ARRAY['delivery1080'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0])",
    )
    .bind(today)
    .execute(fx.pool.raw_pool())
    .await;
    assert!(
        app_worker_metric.is_err(),
        "client writer accepted a worker metric"
    );
    let app_worker_dimension = sqlx::query(
        "SELECT record_motion_pilot_client_samples($1, ARRAY['first_preview'], \
         ARRAY['proof720'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0])",
    )
    .bind(today)
    .execute(fx.pool.raw_pool())
    .await;
    assert!(
        app_worker_dimension.is_err(),
        "client writer accepted a worker dimension"
    );
    let app_slow_other = sqlx::query(
        "SELECT record_motion_pilot_client_samples($1, ARRAY['pin_visible'], \
         ARRAY['desktop'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[1])",
    )
    .bind(today)
    .execute(fx.pool.raw_pool())
    .await;
    assert!(
        app_slow_other.is_err(),
        "slow-frame counter accepted a non-live metric"
    );
    if let Some(maint) = fx.maint.as_ref() {
        let maint_client_metric = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['first_preview'], \
             ARRAY['desktop'], ARRAY[0], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0])",
        )
        .bind(today)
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
        .bind(today)
        .execute(maint.raw_pool())
        .await;
        assert!(
            maint_client_dimension.is_err(),
            "worker writer accepted a client dimension"
        );
        sqlx::query(
            "DELETE FROM motion_pilot_histograms \
             WHERE day = $1 AND metric = 'export_render_ms' AND dimension = 'delivery1080'",
        )
        .bind(today)
        .execute(fx.migrator.raw_pool())
        .await?;
        let called = sqlx::query(
            "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_render_ms'], \
             ARRAY['delivery1080'], ARRAY[22], ARRAY[1], ARRAY[0], ARRAY[0], ARRAY[0])",
        )
        .bind(today)
        .execute(maint.raw_pool())
        .await;
        assert!(called.is_ok(), "worker writer positive control: {called:?}");
        let (status, _, page) =
            call_json(&fx.app, Method::GET, &scorecard, Some(&fx.tok_admin), None).await?;
        assert_eq!(status, StatusCode::OK, "{page}");
        let render_row = row_for(&page, "export_render_ms", "delivery1080");
        assert_eq!(
            render_row.get("p95").and_then(Value::as_u64),
            Some(90_000),
            "{render_row}"
        );
    }

    // Per-user request limiter: 60 requests per window then 429 with Retry-After.
    for _ in 0..60 {
        let (status, value) = fx
            .post_samples(
                &fx.tok_rate,
                json!({"samples": [sample("compare_toggle", 1.0, "desktop")]}),
            )
            .await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{value}");
    }
    let (status, headers, value) = call_json(
        &fx.app,
        Method::POST,
        "/v1/telemetry/motion",
        Some(&fx.tok_rate),
        Some(json!({"samples": [sample("compare_toggle", 1.0, "desktop")]})),
    )
    .await?;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.contains_key(header::RETRY_AFTER));
    assert_eq!(error_code(&value), "rate_limited");

    // Table is content-free and unreachable directly by runtime roles; functions are role-scoped.
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_name = 'motion_pilot_histograms' ORDER BY ordinal_position",
    )
    .fetch_all(fx.migrator.raw_pool())
    .await?;
    assert_eq!(
        columns,
        vec![
            "day",
            "metric",
            "dimension",
            "bucket_counts",
            "error_count",
            "created_at",
            "updated_at",
            "over_budget_count",
            "slow_frame_count",
            "bucket_namespace"
        ]
    );
    let app_select = sqlx::query("SELECT 1 FROM motion_pilot_histograms LIMIT 1")
        .execute(fx.pool.raw_pool())
        .await;
    assert!(
        app_select.is_err(),
        "rantai_app must not read the table directly"
    );
    let app_worker_fn = sqlx::query(
        "SELECT record_motion_pilot_worker_histograms($1, ARRAY['export_queue_ms'], \
         ARRAY['proof720'], ARRAY[0], ARRAY[1], ARRAY[0])",
    )
    .bind(today)
    .execute(fx.pool.raw_pool())
    .await;
    assert!(
        app_worker_fn.is_err(),
        "rantai_app must not call the worker writer"
    );
    if let Some(maint) = fx.maint.as_ref() {
        let maint_insert = sqlx::query(
            "INSERT INTO motion_pilot_histograms (day, metric, dimension, bucket_counts) \
             VALUES ($1, 'first_preview', 'desktop', array_fill(0::bigint, ARRAY[24]))",
        )
        .bind(today)
        .execute(maint.raw_pool())
        .await;
        assert!(
            maint_insert.is_err(),
            "rantai_maintenance must not write the table directly"
        );
        let maint_client_fn = sqlx::query(
            "SELECT record_motion_pilot_client_samples($1, ARRAY['first_preview'], \
             ARRAY['desktop'], ARRAY[0], ARRAY[1])",
        )
        .bind(today)
        .execute(maint.raw_pool())
        .await;
        assert!(
            maint_client_fn.is_err(),
            "rantai_maintenance must not call the client writer"
        );
        let maint_read = sqlx::query("SELECT * FROM read_motion_pilot_histograms($1, $2)")
            .bind(today)
            .bind(today)
            .execute(maint.raw_pool())
            .await;
        assert!(
            maint_read.is_err(),
            "rantai_maintenance must not call the scorecard reader"
        );
    }
    // Silence unused field warnings for fixture identities only used to seed rows.
    let _ = (fx.member, fx.rate_user, fx.admin);
    Ok(())
}

#[tokio::test]
async fn motion_scorecard_listed_staff_user_gets_200() -> TestResult {
    let Some(fx) = enter(
        "motion_scorecard_listed_staff_user_gets_200",
        StaffList::SameAsAdmin,
    )
    .await?
    else {
        return Ok(());
    };
    let today = Utc::now().date_naive();
    let uri = format!("/v1/admin/motion/scorecard?from={today}&to={today}");
    let (status, _, value) =
        call_json(&fx.app, Method::GET, &uri, Some(&fx.tok_admin), None).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    Ok(())
}

#[tokio::test]
async fn motion_scorecard_unlisted_tenant_admin_gets_404() -> TestResult {
    let Some(fx) = enter(
        "motion_scorecard_unlisted_tenant_admin_gets_404",
        StaffList::UnlistedAdmin,
    )
    .await?
    else {
        return Ok(());
    };
    let today = Utc::now().date_naive();
    let uri = format!("/v1/admin/motion/scorecard?from={today}&to={today}");
    let (status, _, value) =
        call_json(&fx.app, Method::GET, &uri, Some(&fx.tok_admin), None).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
    assert_eq!(error_code(&value), "not_found");
    Ok(())
}

#[tokio::test]
async fn motion_scorecard_with_staff_setting_unset_gets_404() -> TestResult {
    let Some(fx) = enter(
        "motion_scorecard_with_staff_setting_unset_gets_404",
        StaffList::Unset,
    )
    .await?
    else {
        return Ok(());
    };
    let today = Utc::now().date_naive();
    let uri = format!("/v1/admin/motion/scorecard?from={today}&to={today}");
    for token in [&fx.tok_admin, &fx.tok_member] {
        let (status, _, value) = call_json(&fx.app, Method::GET, &uri, Some(token), None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{value}");
        assert_eq!(error_code(&value), "not_found");
    }
    let (status, _, value) = call_json(&fx.app, Method::GET, &uri, None, None).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{value}");
    assert_eq!(error_code(&value), "unauthenticated");
    Ok(())
}
