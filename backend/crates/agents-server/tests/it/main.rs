//! Dual-transport (Cookie + Bearer) HTTP tenancy, RBAC, CSRF, and route contract tests for `agents-server`.
//!
//! Runs against real PostgreSQL 18 on `rantai_app` (`NOSUPERUSER NOBYPASSRLS`) and proves:
//! - Both Cookie (`__Host-rantai_session`) and Bearer (`rsa_...`) transports authenticate cleanly.
//! - C1: Missing signing secret fails closed (503).
//! - H1: `GET /v1/admin/audit-events` denies unprivileged member (403) and allows tenant admin (200)
//!   while isolating Tenant B completely.
//! - H2: `POST /v1/prisms/{id}/preview-url` denies missing/ungranted prisms (404) and allows granted
//!   existing prism+version (200).
//! - Cookie mutations require an allowed `Origin` header (403 on cross-origin), while Bearer skips Origin CSRF.

use std::sync::Arc;

use agents_auth::csrf::COOKIE_NAME;
use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::audit::{AuditOutcome, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, CapabilitiesResponse, PrincipalKind, RbacStore};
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
async fn dual_transport_tenancy_rbac_csrf_and_openapi_routes()
-> Result<(), Box<dyn std::error::Error>> {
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
    let admin_a = UserId::new();
    let member_a = UserId::new();
    let admin_b = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Srv-A'), ($3, $4, 'Srv-B')")
        .bind(tenant_a.as_uuid())
        .bind(format!("srv-a-{tenant_a}"))
        .bind(tenant_b.as_uuid())
        .bind(format!("srv-b-{tenant_b}"))
        .execute(pool.raw_pool())
        .await?;

    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES \
         ($1, $2, 'Admin A'), ($3, $4, 'Member A'), ($5, $6, 'Admin B')",
    )
    .bind(admin_a.as_uuid())
    .bind(format!("admina-{admin_a}@example.test"))
    .bind(member_a.as_uuid())
    .bind(format!("membera-{member_a}@example.test"))
    .bind(admin_b.as_uuid())
    .bind(format!("adminb-{admin_b}@example.test"))
    .execute(pool.raw_pool())
    .await?;

    let prism_a = Uuid::now_v7();
    let ungranted_prism_a = Uuid::now_v7();

    // Seed Tenant A: admin_a (has audit.read + prism.view + grants), member_a (no roles/grants),
    // an audit event, and two prisms (one granted to admin_a, one ungranted).
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        for (uid, slug) in [(admin_a, "admin"), (member_a, "member")] {
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_a.as_uuid())
            .bind(uid.as_uuid())
            .bind(slug)
            .execute(tx.conn())
            .await?;
        }
        let admin_role = RbacStore::create_role(
            &mut tx,
            "tenant_admin",
            "Tenant Admin",
            &[
                "tenant.view".to_owned(),
                "audit.read".to_owned(),
                "prism.view".to_owned(),
            ],
        )
        .await?;
        RbacStore::assign_role(&mut tx, admin_a, admin_role, None).await?;
        let member_role =
            RbacStore::create_role(&mut tx, "member", "Member", &["tenant.view".to_owned()])
                .await?;
        RbacStore::assign_role(&mut tx, member_a, member_role, None).await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "tenant",
            tenant_a.as_uuid(),
            PrincipalKind::User,
            member_a.as_uuid(),
            AccessLevel::View,
        )
        .await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "tenant",
            tenant_a.as_uuid(),
            PrincipalKind::User,
            admin_a.as_uuid(),
            AccessLevel::Admin,
        )
        .await?;

        for pid in [prism_a, ungranted_prism_a] {
            sqlx::query(
                "INSERT INTO prisms (id, tenant_id, owner_user_id, kind, title) VALUES ($1, $2, $3, 'html', 'Demo')",
            )
            .bind(pid)
            .bind(tenant_a.as_uuid())
            .bind(admin_a.as_uuid())
            .execute(tx.conn())
            .await?;
            sqlx::query(
                "INSERT INTO prism_versions (id, tenant_id, prism_id, version, manifest_object_key, content_sha256) \
                 VALUES ($1, $2, $3, 1, 'k', 'h')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_a.as_uuid())
            .bind(pid)
            .execute(tx.conn())
            .await?;
        }
        RbacStore::upsert_resource_grant(
            &mut tx,
            "prism",
            prism_a,
            PrincipalKind::User,
            admin_a.as_uuid(),
            AccessLevel::View,
        )
        .await?;

        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(admin_a),
                action: "server.test.secret".to_owned(),
                resource_kind: "prism".to_owned(),
                resource_id: Some(prism_a),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: "req_srv_a".to_owned(),
                metadata: serde_json::json!({}),
            },
        )
        .await?;
        tx.commit().await?;
    }

    // Seed Tenant B: admin_b has full admin role inside Tenant B (must still see 0 Tenant A rows).
    {
        let mut tx = pool.begin_tenant(tenant_b, Some(admin_b)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_b.as_uuid())
        .bind(admin_b.as_uuid())
        .execute(tx.conn())
        .await?;
        let role_b = RbacStore::create_role(
            &mut tx,
            "tenant_admin",
            "Tenant Admin",
            &["tenant.view".to_owned(), "audit.read".to_owned()],
        )
        .await?;
        RbacStore::assign_role(&mut tx, admin_b, role_b, None).await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "tenant",
            tenant_b.as_uuid(),
            PrincipalKind::User,
            admin_b.as_uuid(),
            AccessLevel::Admin,
        )
        .await?;
        tx.commit().await?;
    }

    let (_, cookie_admin_a) =
        SessionService::issue_cookie_session(&pool, tenant_a, admin_a, "web").await?;
    let pair_admin_a =
        SessionService::issue_bearer_session(&pool, tenant_a, admin_a, ClientKind::Mobile, "ios")
            .await?;
    let pair_member_a = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        member_a,
        ClientKind::Mobile,
        "android",
    )
    .await?;
    let pair_admin_b =
        SessionService::issue_bearer_session(&pool, tenant_b, admin_b, ClientKind::Mobile, "ios")
            .await?;

    // C1 regression proof: AppState::default() has NO hard-coded signing secret -> fails closed (503).
    let (no_secret_app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    });
    let no_secret_res = no_secret_app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{prism_a}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_admin_a.access_token),
                )
                .body(Body::from(r#"{"version":1,"ttlSeconds":120}"#))?,
        )
        .await?;
    assert_eq!(no_secret_res.status(), StatusCode::SERVICE_UNAVAILABLE);

    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool),
        preview_signing_secret: Some(Arc::from(b"test-only-32-byte-signing-secret!".as_slice())),
        ..AppState::default()
    });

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

    // 2. Unauthenticated -> 401 + WWW-Authenticate: Bearer; query token -> 401.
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
    let qres = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/v1/me/capabilities?access_token={}",
                    pair_admin_a.access_token
                ))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(qres.status(), StatusCode::UNAUTHORIZED);

    // 3. Dual-transport capabilities positive controls (Cookie + Bearer).
    for req in [
        Request::builder()
            .uri("/v1/me/capabilities")
            .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_admin_a}"))
            .body(Body::empty())?,
        Request::builder()
            .uri("/v1/me/capabilities")
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", pair_admin_a.access_token),
            )
            .body(Body::empty())?,
    ] {
        let res = app.clone().oneshot(req).await?;
        assert_eq!(res.status(), StatusCode::OK);
        let caps: CapabilitiesResponse =
            serde_json::from_slice(&res.into_body().collect().await?.to_bytes())?;
        assert_eq!(caps.tenant_id, tenant_a);
        assert_eq!(caps.user_id, admin_a);
    }

    // 4. H1 regression proof: member without audit.read gets 403; admin_a gets 200 (1 row);
    //    Tenant B's admin gets 200 with 0 Tenant A rows.
    let member_audit = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/audit-events")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_member_a.access_token),
                )
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(member_audit.status(), StatusCode::FORBIDDEN);

    let admin_a_audit = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/audit-events")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_admin_a.access_token),
                )
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(admin_a_audit.status(), StatusCode::OK);
    let page_a: agents_db::audit::AuditPage =
        serde_json::from_slice(&admin_a_audit.into_body().collect().await?.to_bytes())?;
    assert_eq!(page_a.data.len(), 1);

    let admin_b_audit = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/audit-events")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_admin_b.access_token),
                )
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(admin_b_audit.status(), StatusCode::OK);
    let page_b: agents_db::audit::AuditPage =
        serde_json::from_slice(&admin_b_audit.into_body().collect().await?.to_bytes())?;
    assert!(
        page_b.data.is_empty(),
        "Tenant B must see 0 audit events from Tenant A"
    );

    // 5. H2 + CSRF regression proofs on POST /v1/prisms/{id}/preview-url:
    let preview_body = r#"{"version":1,"ttlSeconds":120}"#;

    // Cross-origin cookie mutation rejected (403).
    let evil_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{prism_a}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_admin_a}"))
                .header(header::ORIGIN, "https://evil.attacker")
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(evil_cookie.status(), StatusCode::FORBIDDEN);

    // Non-existent prism -> 404.
    let missing_prism = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{}/preview-url", Uuid::now_v7()))
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_admin_a.access_token),
                )
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(missing_prism.status(), StatusCode::NOT_FOUND);

    // Existing prism WITHOUT L5 grant -> 404 (no existence leak).
    let ungranted = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{ungranted_prism_a}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_admin_a.access_token),
                )
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(ungranted.status(), StatusCode::NOT_FOUND);

    // Cross-tenant prism_a requested by Tenant B -> 404.
    let cross_tenant_prism = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{prism_a}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_admin_b.access_token),
                )
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(cross_tenant_prism.status(), StatusCode::NOT_FOUND);

    // Granted prism + allowed origin cookie -> 200; Bearer skips Origin CSRF -> 200.
    let ok_cookie = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("/v1/prisms/{prism_a}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie_admin_a}"))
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
                .uri(format!("/v1/prisms/{prism_a}/preview-url"))
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::AUTHORIZATION,
                    format!("Bearer {}", pair_admin_a.access_token),
                )
                .body(Body::from(preview_body))?,
        )
        .await?;
    assert_eq!(ok_bearer.status(), StatusCode::OK);

    // 6. Billing plans returns exact locked 5-tier IDR ladder.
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
