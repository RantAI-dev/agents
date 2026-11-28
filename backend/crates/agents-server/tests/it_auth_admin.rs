//! Live PostgreSQL 18 integration tests for Slice P2-A: email login cookies, SSO discovery,
//! logout revocation, admin governance RBAC/tenancy, offboarding, and SCIM 2.0 PATCH.
//!
//! Run with `MIGRATOR_DATABASE_URL`, `DATABASE_URL`, and `CI=true` set. Every authenticated call
//! goes through the real router and the `rantai_app` pool (`NOSUPERUSER NOBYPASSRLS`).

use std::error::Error;

use agents_auth::csrf::COOKIE_NAME;
use agents_auth::password::hash_password;
use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::audit::AuditStore;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T> = Result<T, Box<dyn Error>>;

const ADMIN_PERMISSIONS: &[&str] = &[
    "tenant.view",
    "users.read",
    "users.write",
    "roles.read",
    "roles.write",
    "org_units.read",
    "org_units.write",
    "scim.write",
];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorDetail {
    code: String,
    request_id: String,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: ErrorDetail,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoginBody {
    user_id: Uuid,
    tenant_id: Uuid,
    display_name: String,
    session_id: Uuid,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SsoBody {
    mode: String,
    provider_id: Option<Uuid>,
    issuer_url: Option<String>,
    client_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListBody<T> {
    data: Vec<T>,
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminUserBody {
    user_id: Uuid,
    email: String,
    display_name: String,
    role_slug: String,
    status: String,
    authz_epoch: i32,
}

#[derive(Debug, Deserialize)]
struct IdBody {
    id: Uuid,
}

#[derive(Debug, Deserialize)]
struct OkBody {
    ok: bool,
}

struct Fx {
    pool: DbPool,
    tenant_a: TenantId,
    admin_a: UserId,
    member_a: UserId,
    target_a: UserId,
    email: String,
    password: String,
    domain: String,
    provider_id: Uuid,
    issuer_url: String,
    client_id: String,
    admin_a_token: String,
    member_a_token: String,
    admin_b_token: String,
    target_a_token: String,
}

async fn fixture() -> TestResult<Option<Fx>> {
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL").ok();
    let app_url = std::env::var("DATABASE_URL").ok();
    let (Some(migrator_url), Some(app_url)) = (migrator_url, app_url) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 8).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let admin_a = UserId::new();
    let member_a = UserId::new();
    let target_a = UserId::new();
    let admin_b = UserId::new();
    let email = format!("p2a-admin-{admin_a}@example.test");
    let password = "S3cure-p2a-pass!";
    let password_hash = hash_password(password).await?;
    let domain = format!("corp-{admin_a}.example");
    let provider_id = Uuid::now_v7();
    let issuer_url = format!("https://idp.example/{provider_id}");
    let client_id = format!("p2a-client-{provider_id}");

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'P2A A'), ($3, $4, 'P2A B')")
        .bind(tenant_a.as_uuid())
        .bind(format!("p2a-a-{tenant_a}"))
        .bind(tenant_b.as_uuid())
        .bind(format!("p2a-b-{tenant_b}"))
        .execute(pool.raw_pool())
        .await?;

    sqlx::query(
        "INSERT INTO users (id, email, display_name, password_hash) VALUES \
           ($1, $2, 'Admin A', $3), ($4, $5, 'Member A', NULL), \
           ($6, $7, 'Target A', NULL), ($8, $9, 'Admin B', NULL)",
    )
    .bind(admin_a.as_uuid())
    .bind(&email)
    .bind(&password_hash)
    .bind(member_a.as_uuid())
    .bind(format!("p2a-member-{member_a}@example.test"))
    .bind(target_a.as_uuid())
    .bind(format!("p2a-target-{target_a}@example.test"))
    .bind(admin_b.as_uuid())
    .bind(format!("p2a-adminb-{admin_b}@example.test"))
    .execute(pool.raw_pool())
    .await?;

    let permissions: Vec<String> = ADMIN_PERMISSIONS.iter().map(|p| (*p).to_owned()).collect();
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        for (user, slug) in [
            (admin_a, "admin"),
            (member_a, "member"),
            (target_a, "member"),
        ] {
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_a.as_uuid())
            .bind(user.as_uuid())
            .bind(slug)
            .execute(tx.conn())
            .await?;
        }
        let role =
            RbacStore::create_role(&mut tx, "tenant_admin", "Tenant Admin", &permissions).await?;
        RbacStore::assign_role(&mut tx, admin_a, role, None).await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "tenant",
            tenant_a.as_uuid(),
            PrincipalKind::User,
            admin_a.as_uuid(),
            AccessLevel::Admin,
        )
        .await?;

        // One verified OIDC provider and one disabled SAML provider confirmed via DNS TXT proof (M5).
        sqlx::query(
            "INSERT INTO identity_providers \
               (id, tenant_id, kind, display_name, issuer_url, client_id, pending_domain, dns_txt_token, is_enabled) \
             VALUES ($1, $2, 'oidc', 'Corp IDP', $3, $4, $5, 'txt-proof-corp-1234', true)",
        )
        .bind(provider_id)
        .bind(tenant_a.as_uuid())
        .bind(&issuer_url)
        .bind(&client_id)
        .bind(&domain)
        .execute(tx.conn())
        .await?;
        let confirmed: String =
            sqlx::query_scalar("SELECT confirm_verified_idp_domain($1, $2, 'txt-proof-corp-1234')")
                .bind(provider_id)
                .bind(&domain)
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(confirmed, "confirmed");

        let disabled_idp = Uuid::now_v7();
        let disabled_domain = format!("disabled-{admin_a}.example");
        sqlx::query(
            "INSERT INTO identity_providers \
               (id, tenant_id, kind, display_name, issuer_url, client_id, pending_domain, dns_txt_token, is_enabled) \
             VALUES ($1, $2, 'saml', 'Disabled IDP', 'https://disabled.example', 'disabled-client', $3, 'txt-proof-dis-1234', false)",
        )
        .bind(disabled_idp)
        .bind(tenant_a.as_uuid())
        .bind(&disabled_domain)
        .execute(tx.conn())
        .await?;
        let confirmed_disabled: String =
            sqlx::query_scalar("SELECT confirm_verified_idp_domain($1, $2, 'txt-proof-dis-1234')")
                .bind(disabled_idp)
                .bind(&disabled_domain)
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(confirmed_disabled, "confirmed");
        tx.commit().await?;
    }

    {
        let mut tx = pool.begin_tenant(tenant_b, Some(admin_b)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_b.as_uuid())
        .bind(admin_b.as_uuid())
        .execute(tx.conn())
        .await?;
        let role =
            RbacStore::create_role(&mut tx, "tenant_admin", "Tenant Admin", &permissions).await?;
        RbacStore::assign_role(&mut tx, admin_b, role, None).await?;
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

    let admin_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        admin_a,
        ClientKind::Web,
        "p2a-admin-a",
    )
    .await?
    .access_token;
    let member_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        member_a,
        ClientKind::Web,
        "p2a-member-a",
    )
    .await?
    .access_token;
    let admin_b_token = SessionService::issue_bearer_session(
        &pool,
        tenant_b,
        admin_b,
        ClientKind::Web,
        "p2a-admin-b",
    )
    .await?
    .access_token;
    let target_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        target_a,
        ClientKind::Web,
        "p2a-target-a",
    )
    .await?
    .access_token;

    Ok(Some(Fx {
        pool,
        tenant_a,
        admin_a,
        member_a,
        target_a,
        email,
        password: password.to_owned(),
        domain,
        provider_id,
        issuer_url,
        client_id,
        admin_a_token,
        member_a_token,
        admin_b_token,
        target_a_token,
    }))
}

fn app(pool: DbPool) -> Router {
    build_router_and_openapi(AppState {
        db: Some(pool),
        ..AppState::default()
    })
    .0
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn body_of<T: DeserializeOwned>(res: Response) -> TestResult<T> {
    let bytes = res.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&bytes)?)
}

fn bearer_request(method: Method, uri: &str, token: &str, body: &str) -> TestResult<Request<Body>> {
    Ok(Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, bearer(token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))?)
}

async fn has_audit_action(fx: &Fx, action: &str) -> TestResult<bool> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.admin_a)).await?;
    let page = AuditStore::list_page(&mut tx, 100, None).await?;
    tx.commit().await?;
    Ok(page.data.iter().any(|event| event.action == action))
}

#[tokio::test]
async fn login_sets_host_cookie_and_rejects_bad_password_uniformly() -> TestResult<()> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let router = app(fx.pool.clone());

    let ok = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "email": fx.email, "password": fx.password }).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(ok.status(), StatusCode::OK);
    let set_cookie = ok
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .ok_or("login did not set a session cookie")?
        .to_owned();
    for fragment in [
        "__Host-rantai_session=",
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
        "Path=/",
        "Max-Age=2592000",
    ] {
        assert!(
            set_cookie.contains(fragment),
            "cookie {set_cookie} is missing {fragment}"
        );
    }
    let login: LoginBody = body_of(ok).await?;
    assert_eq!(login.user_id, fx.admin_a.as_uuid());
    assert_eq!(login.tenant_id, fx.tenant_a.as_uuid());
    assert_eq!(login.display_name, "Admin A");
    assert_eq!(login.session_id.get_version_num(), 7);
    let (name, token) = set_cookie
        .split_once('=')
        .ok_or("malformed session cookie")?;
    assert_eq!(name, COOKIE_NAME);
    let token = token
        .split(';')
        .next()
        .ok_or("malformed session cookie value")?;
    assert!(token.starts_with("rsc_"));

    let capabilities = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::COOKIE, format!("{COOKIE_NAME}={token}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(capabilities.status(), StatusCode::OK);
    assert!(has_audit_action(&fx, "auth.login").await?);

    for password in ["wrong-password", ""] {
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/login")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "email": fx.email, "password": password }).to_string(),
                    ))?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert!(res.headers().get(header::SET_COOKIE).is_none());
        let error: ErrorEnvelope = body_of(res).await?;
        assert_eq!(error.error.code, "unauthenticated");
    }

    let unknown = router
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "email": "nobody@example.test", "password": "x" })
                        .to_string(),
                ))?,
        )
        .await?;
    assert_eq!(unknown.status(), StatusCode::UNAUTHORIZED);
    let error: ErrorEnvelope = body_of(unknown).await?;
    assert_eq!(error.error.code, "unauthenticated");
    assert!(!error.error.request_id.is_empty());
    Ok(())
}

#[tokio::test]
async fn logout_revokes_the_family_and_clears_the_cookie() -> TestResult<()> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let router = app(fx.pool.clone());

    let res = router
        .clone()
        .oneshot(bearer_request(
            Method::POST,
            "/v1/auth/logout",
            &fx.admin_a_token,
            "",
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let cleared = res
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .ok_or("logout did not clear the cookie")?;
    assert!(cleared.contains("Max-Age=0"));
    assert!(cleared.contains(COOKIE_NAME));
    let ok: OkBody = body_of(res).await?;
    assert!(ok.ok);

    let after = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::AUTHORIZATION, bearer(&fx.admin_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);

    // Cookie mutations require an allowed Origin; Bearer does not.
    let (_, cookie) =
        SessionService::issue_cookie_session(&fx.pool, fx.tenant_a, fx.member_a, "web").await?;
    let no_origin = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/logout")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(no_origin.status(), StatusCode::FORBIDDEN);
    let still_valid = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(still_valid.status(), StatusCode::OK);

    let with_origin = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/logout")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie}"))
                .header(header::ORIGIN, "https://app.rantai.ai")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(with_origin.status(), StatusCode::OK);
    let revoked = router
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    assert!(has_audit_action(&fx, "auth.logout").await?);
    Ok(())
}

#[tokio::test]
async fn sso_discovery_returns_oidc_only_for_verified_enabled_domains() -> TestResult<()> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let router = app(fx.pool.clone());

    let discovered = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/auth/sso/discover")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    serde_json::json!({ "email": format!("someone@{}", fx.domain) }).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(discovered.status(), StatusCode::OK);
    let body: SsoBody = body_of(discovered).await?;
    assert_eq!(body.mode, "oidc");
    assert_eq!(body.provider_id, Some(fx.provider_id));
    assert_eq!(body.issuer_url.as_deref(), Some(fx.issuer_url.as_str()));
    assert_eq!(body.client_id.as_deref(), Some(fx.client_id.as_str()));

    for email in [
        format!("someone@unknown-{}.example", fx.admin_a),
        format!("someone@disabled-{}.example", fx.admin_a),
        "not-an-email".to_owned(),
    ] {
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/v1/auth/sso/discover")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        serde_json::json!({ "email": email }).to_string(),
                    ))?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::OK);
        let fallback: SsoBody = body_of(res).await?;
        assert_eq!(fallback.mode, "password");
        assert!(fallback.provider_id.is_none());
        assert!(fallback.issuer_url.is_none());
        assert!(fallback.client_id.is_none());
    }
    Ok(())
}

#[tokio::test]
async fn admin_routes_enforce_rbac_and_tenant_isolation() -> TestResult<()> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let router = app(fx.pool.clone());

    for path in ["/v1/admin/users", "/v1/admin/roles", "/v1/admin/org-units"] {
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::AUTHORIZATION, bearer(&fx.member_a_token))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "member read {path}");
    }
    for (method, path, body) in [
        (
            Method::POST,
            format!("/v1/admin/users/{}/offboard", fx.target_a),
            "{}".to_owned(),
        ),
        (
            Method::POST,
            "/v1/admin/roles".to_owned(),
            r#"{"slug":"denied-role","name":"Denied","permissions":[]}"#.to_owned(),
        ),
        (
            Method::POST,
            "/v1/admin/org-units".to_owned(),
            r#"{"name":"Denied Unit"}"#.to_owned(),
        ),
    ] {
        let res = router
            .clone()
            .oneshot(bearer_request(method, &path, &fx.member_a_token, &body)?)
            .await?;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "member write {path}");
    }

    let users = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/users")
                .header(header::AUTHORIZATION, bearer(&fx.admin_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(users.status(), StatusCode::OK);
    let users: ListBody<AdminUserBody> = body_of(users).await?;
    assert!(users.next_cursor.is_none());
    let target = users
        .data
        .iter()
        .find(|row| row.user_id == fx.target_a.as_uuid())
        .ok_or("target user missing from admin list")?;
    assert_eq!(target.status, "active");
    assert_eq!(target.role_slug, "member");
    assert_eq!(target.display_name, "Target A");
    assert!(target.email.starts_with("p2a-target-"));
    assert!(target.authz_epoch >= 1);
    assert_eq!(users.data.len(), 3);

    let roles = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/roles")
                .header(header::AUTHORIZATION, bearer(&fx.admin_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(roles.status(), StatusCode::OK);
    let roles: ListBody<IdBody> = body_of(roles).await?;
    assert!(!roles.data.is_empty());

    let role = router
        .clone()
        .oneshot(bearer_request(
            Method::POST,
            "/v1/admin/roles",
            &fx.admin_a_token,
            &serde_json::json!({
                "slug": format!("auditor-{}", fx.admin_a),
                "name": "Auditor",
                "permissions": ["tenant.view"]
            })
            .to_string(),
        )?)
        .await?;
    assert_eq!(role.status(), StatusCode::CREATED);
    let created_role: IdBody = body_of(role).await?;

    let unit = router
        .clone()
        .oneshot(bearer_request(
            Method::POST,
            "/v1/admin/org-units",
            &fx.admin_a_token,
            &serde_json::json!({ "name": "Engineering" }).to_string(),
        )?)
        .await?;
    assert_eq!(unit.status(), StatusCode::CREATED);
    let created_unit: IdBody = body_of(unit).await?;
    let child = router
        .clone()
        .oneshot(bearer_request(
            Method::POST,
            "/v1/admin/org-units",
            &fx.admin_a_token,
            &serde_json::json!({ "name": "Platform", "parentId": created_unit.id }).to_string(),
        )?)
        .await?;
    assert_eq!(child.status(), StatusCode::CREATED);
    let created_child: IdBody = body_of(child).await?;

    let units = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/admin/org-units")
                .header(header::AUTHORIZATION, bearer(&fx.admin_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(units.status(), StatusCode::OK);
    let units: ListBody<IdBody> = body_of(units).await?;
    assert_eq!(units.data.len(), 2);

    // The closure table is maintained in the same transaction as the unit insert.
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.admin_a)).await?;
    let closure_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM org_unit_closure WHERE tenant_id = $1 AND descendant_id = $2",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(created_child.id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(closure_rows >= 2);

    // Tenant B's admin sees none of Tenant A's identities, roles, or units.
    for path in ["/v1/admin/users", "/v1/admin/roles", "/v1/admin/org-units"] {
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header(header::AUTHORIZATION, bearer(&fx.admin_b_token))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await?.to_bytes();
        let raw: serde_json::Value = serde_json::from_slice(&bytes)?;
        let data = raw
            .get("data")
            .and_then(serde_json::Value::as_array)
            .ok_or("list response has no data array")?;
        assert!(
            data.iter().all(|row| {
                row.get("id").and_then(serde_json::Value::as_str)
                    != Some(created_role.id.to_string().as_str())
            }),
            "Tenant B leaked a Tenant A role on {path}"
        );
        assert!(
            data.iter().all(|row| {
                row.get("userId").and_then(serde_json::Value::as_str)
                    != Some(fx.admin_a.to_string().as_str())
                    && row.get("userId").and_then(serde_json::Value::as_str)
                        != Some(fx.member_a.to_string().as_str())
                    && row.get("userId").and_then(serde_json::Value::as_str)
                        != Some(fx.target_a.to_string().as_str())
            }),
            "Tenant B leaked a Tenant A user on {path}"
        );
        assert!(
            data.iter().all(|row| {
                row.get("id").and_then(serde_json::Value::as_str)
                    != Some(created_unit.id.to_string().as_str())
            }),
            "Tenant B leaked a Tenant A org unit on {path}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn admin_offboard_invalidates_live_bearer_and_records_audit() -> TestResult<()> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let router = app(fx.pool.clone());
    let before = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::AUTHORIZATION, bearer(&fx.target_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(before.status(), StatusCode::OK);

    let missing = router
        .clone()
        .oneshot(bearer_request(
            Method::POST,
            &format!("/v1/admin/users/{}/offboard", Uuid::now_v7()),
            &fx.admin_a_token,
            "",
        )?)
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let offboard = router
        .clone()
        .oneshot(bearer_request(
            Method::POST,
            &format!("/v1/admin/users/{}/offboard", fx.target_a),
            &fx.admin_a_token,
            "",
        )?)
        .await?;
    assert_eq!(offboard.status(), StatusCode::OK);
    let ok: OkBody = body_of(offboard).await?;
    assert!(ok.ok);

    let after = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::AUTHORIZATION, bearer(&fx.target_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);

    let users = router
        .oneshot(
            Request::builder()
                .uri("/v1/admin/users")
                .header(header::AUTHORIZATION, bearer(&fx.admin_a_token))
                .body(Body::empty())?,
        )
        .await?;
    let users: ListBody<AdminUserBody> = body_of(users).await?;
    let target = users
        .data
        .iter()
        .find(|row| row.user_id == fx.target_a.as_uuid())
        .ok_or("offboarded user missing")?;
    assert_eq!(target.status, "offboarded");
    assert!(target.authz_epoch >= 2);
    assert!(has_audit_action(&fx, "admin.user.offboard").await?);
    Ok(())
}

#[tokio::test]
async fn scim_patch_offboards_and_rejects_privileged_paths() -> TestResult<()> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let router = app(fx.pool.clone());

    // A SCIM bearer scoped to Tenant B cannot reach a Tenant A user.
    let cross_tenant = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/v1/scim/v2/Users/{}", fx.target_a))
                .header(header::AUTHORIZATION, bearer(&fx.admin_b_token))
                .header(header::CONTENT_TYPE, "application/scim+json")
                .body(Body::from(
                    r#"{"Operations":[{"op":"replace","path":"active","value":false}]}"#,
                ))?,
        )
        .await?;
    assert_eq!(cross_tenant.status(), StatusCode::NOT_FOUND);

    // Privilege-bearing SCIM paths are rejected by the pure validator.
    let forbidden = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/v1/scim/v2/Users/{}", fx.member_a))
                .header(header::AUTHORIZATION, bearer(&fx.admin_a_token))
                .header(header::CONTENT_TYPE, "application/scim+json")
                .body(Body::from(
                    r#"{"Operations":[{"op":"replace","path":"entitlements","value":"admin"}]}"#,
                ))?,
        )
        .await?;
    assert_eq!(forbidden.status(), StatusCode::BAD_REQUEST);
    let error: ErrorEnvelope = body_of(forbidden).await?;
    assert_eq!(error.error.code, "invalid_request");

    let before = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::AUTHORIZATION, bearer(&fx.target_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(before.status(), StatusCode::OK);

    let deactivate = router
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::PATCH)
                .uri(format!("/v1/scim/v2/Users/{}", fx.target_a))
                .header(header::AUTHORIZATION, bearer(&fx.admin_a_token))
                .header(header::CONTENT_TYPE, "application/scim+json")
                .body(Body::from(
                    r#"{"Operations":[{"op":"replace","path":"active","value":false}]}"#,
                ))?,
        )
        .await?;
    assert_eq!(deactivate.status(), StatusCode::OK);
    let ok: OkBody = body_of(deactivate).await?;
    assert!(ok.ok);

    let after = router
        .oneshot(
            Request::builder()
                .uri("/v1/me/capabilities")
                .header(header::AUTHORIZATION, bearer(&fx.target_a_token))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);
    assert!(has_audit_action(&fx, "scim.user.offboard").await?);
    Ok(())
}

#[test]
fn openapi_registers_every_slice_p2_a_path() {
    let (_, openapi) = build_router_and_openapi(AppState::default());
    for path in [
        "/v1/auth/login",
        "/v1/auth/logout",
        "/v1/auth/sso/discover",
        "/v1/admin/users",
        "/v1/admin/users/{id}/offboard",
        "/v1/admin/roles",
        "/v1/admin/org-units",
        "/v1/scim/v2/Users/{id}",
    ] {
        assert!(
            openapi.paths.paths.contains_key(path),
            "missing OpenAPI path {path}"
        );
    }
}
