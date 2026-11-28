//! Dual-transport (Cookie + Bearer) HTTP tenancy, CSRF, and route contract tests for `agents-server`.
//!
//! Runs against real PostgreSQL 18 on `rantai_app` (`NOSUPERUSER NOBYPASSRLS`) and proves:
//! - Both Cookie (`__Host-rantai_session`) and Bearer (`rsa_...`) transports authenticate cleanly.
//! - Tenant A sees its own audit events & capabilities (positive control); Tenant B sees 0 of Tenant A's rows.
//! - Cookie mutations require an allowed `Origin` header (403 on cross-origin), while Bearer skips Origin CSRF.
//! - Query-string tokens are rejected (401) and unauthenticated callers receive `WWW-AUTHENTICATE: Bearer`.

use agents_auth::csrf::COOKIE_NAME;
use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::CapabilitiesResponse;
use agents_kernel::{TenantId, UserId};
use agents_server::routes::{BillingPlansResponse, PreviewUrlResponse};
use agents_server::{AppState, build_router_and_openapi};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;
use uuid::Uuid;

fn test_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

#[tokio::test]
async fn dual_transport_tenancy_csrf_and_openapi_routes() -> Result<(), Box<dyn std::error::Error>>
{
    let Some((migrator_url, app_url)) = test_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };

    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_a = UserId::new();
    let user_b = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Srv-A'), ($3, $4, 'Srv-B')")
        .bind(tenant_a.as_uuid())
        .bind(format!("srv-a-{tenant_a}"))
        .bind(tenant_b.as_uuid())
        .bind(format!("srv-b-{tenant_b}"))
        .execute(pool.raw_pool())
        .await?;

    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'User A'), ($3, $4, 'User B')",
    )
    .bind(user_a.as_uuid())
    .bind(format!("srva-{user_a}@example.test"))
    .bind(user_b.as_uuid())
    .bind(format!("srvb-{user_b}@example.test"))
    .execute(pool.raw_pool())
    .await?;

    // Seed memberships and an audit event strictly inside Tenant A.
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .execute(tx.conn())
        .await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(user_a),
                action: "server.test.secret".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: None,
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: "req_srv_a".to_owned(),
                metadata: serde_json::json!({}),
            },
        )
        .await?;
        tx.commit().await?;
    }
    {
        let mut tx = pool.begin_tenant(tenant_b, Some(user_b)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) VALUES ($1, $2, $3, 'member')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_b.as_uuid())
        .bind(user_b.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let (_, cookie_a) =
        SessionService::issue_cookie_session(&pool, tenant_a, user_a, "web").await?;
    let pair_a =
        SessionService::issue_bearer_session(&pool, tenant_a, user_a, ClientKind::Mobile, "ios")
            .await?;
    let pair_b = SessionService::issue_bearer_session(
        &pool,
        tenant_b,
        user_b,
        ClientKind::Mobile,
        "android",
    )
    .await?;

    let state = AppState {
        db: Some(pool),
        ..AppState::default()
    };
    let (app, openapi) = build_router_and_openapi(state);

    // 1. OpenAPI contains all registered v1 paths.
    for path in [
        "/v1/health",
        "/v1/auth/refresh",
        "/v1/auth/mobile/token",
        "/v1/me/capabilities",
        "/v1/admin/audit-events",
        "/v1/billing/plans",
        "/v1/prisms/{id}/preview-url",
    ] {
        assert!(
            openapi.paths.paths.contains_key(path),
            "missing OpenAPI path {path}"
        );
    }

    // 2. Unauthenticated request returns 401 with WWW-Authenticate: Bearer.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        res.headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok()),
        Some("Bearer")
    );

    // 3. Query-string token is rejected even when Bearer header is absent.
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/me/capabilities?access_token={}",
                    pair_a.access_token
                ))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

    // 4. Positive controls: BOTH Cookie and Bearer resolve Tenant A's capabilities.
    for req in [
        Request::builder()
            .uri("/v1/me/capabilities")
            .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_a}"))
            .body(Body::empty())?,
        Request::builder()
            .uri("/v1/me/capabilities")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", pair_a.access_token),
            )
            .body(Body::empty())?,
    ] {
        let res = app.clone().oneshot(req).await?;
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await?.to_bytes();
        let caps: CapabilitiesResponse = serde_json::from_slice(&bytes)?;
        assert_eq!(caps.tenant_id, tenant_a);
        assert_eq!(caps.user_id, user_a);
    }

    // 5. Cross-tenant isolation on /v1/admin/audit-events: Tenant A sees 1 row, Tenant B sees 0.
    let res_a = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/audit-events")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_a.access_token),
                )
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res_a.status(), StatusCode::OK);
    let page_a: agents_db::audit::AuditPage =
        serde_json::from_slice(&res_a.into_body().collect().await?.to_bytes())?;
    assert_eq!(page_a.data.len(), 1);

    let res_b = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/audit-events")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_b.access_token),
                )
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(res_b.status(), StatusCode::OK);
    let page_b: agents_db::audit::AuditPage =
        serde_json::from_slice(&res_b.into_body().collect().await?.to_bytes())?;
    assert!(
        page_b.data.is_empty(),
        "Tenant B must see 0 audit events from Tenant A"
    );

    // 6. Origin CSRF on cookie mutation: cross-origin rejected (403), allowed origin succeeds (200),
    //    and Bearer skips Origin CSRF cleanly (200).
    let prism_id = Uuid::now_v7();
    let preview_body = r#"{"version":1,"ttlSeconds":120}"#;

    let evil_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{prism_id}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_a}"))
                .header(header::ORIGIN, "https://evil.attacker")
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(evil_cookie.status(), StatusCode::FORBIDDEN);

    let ok_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{prism_id}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_a}"))
                .header(header::ORIGIN, "https://app.rantai.ai")
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(ok_cookie.status(), StatusCode::OK);
    let preview: PreviewUrlResponse =
        serde_json::from_slice(&ok_cookie.into_body().collect().await?.to_bytes())?;
    assert!(
        preview
            .preview_url
            .starts_with("https://rantaiusercontent.com/p/")
    );
    assert!(!preview.csp_policy.contains("allow-same-origin"));

    let ok_bearer = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{prism_id}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_a.access_token),
                )
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(ok_bearer.status(), StatusCode::OK);

    // 7. Billing plans returns exact locked 5-tier IDR ladder.
    let plans_res = app
        .oneshot(
            Request::builder()
                .uri("/v1/billing/plans")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(plans_res.status(), StatusCode::OK);
    let plans: BillingPlansResponse =
        serde_json::from_slice(&plans_res.into_body().collect().await?.to_bytes())?;
    assert_eq!(plans.data.len(), 5);
    assert_eq!(plans.topup_price_per_credit.amount, 30);

    Ok(())
}
