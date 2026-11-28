//! Live PostgreSQL 18 integration tests for dual-transport sessions, rotating refresh families,
//! mobile PKCE, and tenant isolation. Run with `MIGRATOR_DATABASE_URL` and `DATABASE_URL` set.

use std::error::Error;

use agents_auth::csrf::{self, COOKIE_NAME, CsrfPolicy};
use agents_auth::oidc;
use agents_auth::sessions::{ClientKind, SessionService};
use agents_auth::tokens;
use agents_auth::{AuthError, AuthTransport};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use axum::http::{HeaderMap, Method, header};
use chrono::{DateTime, Utc};
use tokio::task::JoinSet;

struct Fixture {
    pool: DbPool,
    tenant_a: TenantId,
    user_a: UserId,
    tenant_b: TenantId,
    user_b: UserId,
}

async fn fixture() -> Result<Option<Fixture>, Box<dyn Error>> {
    let (Ok(migrator_url), Ok(app_url)) = (
        std::env::var("MIGRATOR_DATABASE_URL"),
        std::env::var("DATABASE_URL"),
    ) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 12).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_a = UserId::new();
    let user_b = UserId::new();
    sqlx::query(
        "INSERT INTO tenants (id, slug, name) VALUES \
           ($1, $2, 'Auth Tenant A'), ($3, $4, 'Auth Tenant B')",
    )
    .bind(tenant_a.as_uuid())
    .bind(format!("auth-a-{tenant_a}"))
    .bind(tenant_b.as_uuid())
    .bind(format!("auth-b-{tenant_b}"))
    .execute(pool.raw_pool())
    .await?;
    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES \
           ($1, $2, 'User A'), ($3, $4, 'User B')",
    )
    .bind(user_a.as_uuid())
    .bind(format!("user-a-{user_a}@example.test"))
    .bind(user_b.as_uuid())
    .bind(format!("user-b-{user_b}@example.test"))
    .execute(pool.raw_pool())
    .await?;
    for (tenant, user) in [(tenant_a, user_a), (tenant_b, user_b)] {
        let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'member', 'active')",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    Ok(Some(Fixture {
        pool,
        tenant_a,
        user_a,
        tenant_b,
        user_b,
    }))
}

#[tokio::test]
async fn cookie_and_bearer_auth_are_positive_and_negative_controlled() -> Result<(), Box<dyn Error>>
{
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let (session_id, cookie) =
        SessionService::issue_cookie_session(&fx.pool, fx.tenant_a, fx.user_a, "chrome-macos")
            .await?;
    assert!(cookie.starts_with("rsc_"));
    let principal = SessionService::authenticate_cookie(&fx.pool, &cookie).await?;
    assert_eq!(principal.session_id, session_id);
    assert_eq!(principal.user_id, fx.user_a);
    assert_eq!(principal.tenant_id, fx.tenant_a);
    assert_eq!(principal.transport, AuthTransport::Cookie);

    // H3 regression proof: offboarding immediately revokes both cookie and bearer sessions.
    let pair_off = SessionService::issue_bearer_session(
        &fx.pool,
        fx.tenant_b,
        fx.user_b,
        ClientKind::Mobile,
        "iphone",
    )
    .await?;
    let (_, cookie_off) =
        SessionService::issue_cookie_session(&fx.pool, fx.tenant_b, fx.user_b, "web").await?;
    assert!(
        SessionService::authenticate_bearer(&fx.pool, &pair_off.access_token)
            .await
            .is_ok()
    );
    assert!(
        SessionService::authenticate_cookie(&fx.pool, &cookie_off)
            .await
            .is_ok()
    );
    let revoked = SessionService::offboard_user(&fx.pool, fx.tenant_b, fx.user_b).await?;
    assert!(revoked >= 2);
    assert!(matches!(
        SessionService::authenticate_bearer(&fx.pool, &pair_off.access_token).await,
        Err(AuthError::InvalidToken)
    ));
    assert!(matches!(
        SessionService::authenticate_cookie(&fx.pool, &cookie_off).await,
        Err(AuthError::InvalidToken)
    ));
    assert!(matches!(
        SessionService::rotate_refresh_token(&fx.pool, &pair_off.refresh_token).await,
        Err(AuthError::InvalidToken)
    ));

    let pair = SessionService::issue_bearer_session(
        &fx.pool,
        fx.tenant_a,
        fx.user_a,
        ClientKind::Mobile,
        "iphone-16",
    )
    .await?;
    assert!(pair.access_token.starts_with("rsa_"));
    assert!(pair.refresh_token.starts_with("rsr_"));
    let principal = SessionService::authenticate_bearer(&fx.pool, &pair.access_token).await?;
    assert_eq!(principal.session_id, pair.session_id);
    assert_eq!(principal.transport, AuthTransport::Bearer);

    // A refresh token can never authenticate an API request, and transports never cross.
    assert!(matches!(
        SessionService::authenticate_bearer(&fx.pool, &pair.refresh_token).await,
        Err(AuthError::InvalidToken)
    ));
    assert!(
        SessionService::authenticate_cookie(&fx.pool, &pair.access_token)
            .await
            .is_err()
    );
    assert!(
        SessionService::authenticate_cookie(&fx.pool, &pair.refresh_token)
            .await
            .is_err()
    );
    assert!(
        SessionService::authenticate_bearer(&fx.pool, &cookie)
            .await
            .is_err()
    );
    assert!(matches!(
        SessionService::authenticate_cookie(&fx.pool, "rsr_forged").await,
        Err(AuthError::InvalidToken)
    ));

    // Strict transport precedence: a Bearer header short-circuits Origin CSRF entirely.
    let mut headers = HeaderMap::new();
    headers.insert(
        header::AUTHORIZATION,
        format!("Bearer {}", pair.access_token).parse()?,
    );
    headers.insert(header::COOKIE, format!("{COOKIE_NAME}={cookie}").parse()?);
    let no_origins = CsrfPolicy::new(Vec::<String>::new());
    assert_eq!(
        csrf::resolve_transport(&headers, &Method::POST, &no_origins)?,
        Some(AuthTransport::Bearer)
    );
    headers.remove(header::AUTHORIZATION);
    assert!(csrf::resolve_transport(&headers, &Method::POST, &no_origins).is_err());
    headers.insert(header::ORIGIN, "https://app.rantai.ai".parse()?);
    assert_eq!(
        csrf::resolve_transport(
            &headers,
            &Method::POST,
            &CsrfPolicy::new(["https://app.rantai.ai"])
        )?,
        Some(AuthTransport::Cookie)
    );
    assert!(csrf::reject_query_tokens(Some("access_token=rsa_leak")).is_err());

    Ok(())
}

#[tokio::test]
async fn ten_parallel_refreshes_share_the_30s_grace_window_without_revocation()
-> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let pair = SessionService::issue_bearer_session(
        &fx.pool,
        fx.tenant_a,
        fx.user_a,
        ClientKind::Mobile,
        "android-pixel",
    )
    .await?;

    let mut joinset = JoinSet::new();
    for _ in 0..10 {
        let pool = fx.pool.clone();
        let refresh = pair.refresh_token.clone();
        joinset.spawn(async move { SessionService::rotate_refresh_token(&pool, &refresh).await });
    }
    let mut successes = 0;
    while let Some(result) = joinset.join_next().await {
        let rotated = result??;
        assert!(rotated.access_token.starts_with("rsa_"));
        let principal =
            SessionService::authenticate_bearer(&fx.pool, &rotated.access_token).await?;
        assert_eq!(principal.session_id, pair.session_id);
        successes += 1;
    }
    assert_eq!(successes, 10, "all concurrent refreshes must succeed");

    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
    let (revoked, generation): (Option<DateTime<Utc>>, i32) = sqlx::query_as(
        "SELECT family_revoked_at, refresh_generation FROM user_sessions WHERE id = $1",
    )
    .bind(pair.session_id.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    assert!(
        revoked.is_none(),
        "grace-window retries must not revoke the family"
    );
    assert_eq!(generation, 2, "exactly one real rotation must occur");
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn stale_refresh_replay_revokes_family_and_writes_audit_event() -> Result<(), Box<dyn Error>>
{
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let original = SessionService::issue_bearer_session(
        &fx.pool,
        fx.tenant_a,
        fx.user_a,
        ClientKind::Web,
        "laptop",
    )
    .await?;
    let second = SessionService::rotate_refresh_token(&fx.pool, &original.refresh_token).await?;
    let third = SessionService::rotate_refresh_token(&fx.pool, &second.refresh_token).await?;
    assert!(third.refresh_token.starts_with("rsr_"));

    assert!(matches!(
        SessionService::rotate_refresh_token(&fx.pool, &original.refresh_token).await,
        Err(AuthError::SessionRevoked)
    ));
    assert!(
        SessionService::authenticate_bearer(&fx.pool, &third.access_token)
            .await
            .is_err()
    );

    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
    let revoked: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT family_revoked_at FROM user_sessions WHERE id = $1")
            .bind(original.session_id.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    assert!(revoked.is_some(), "reuse must revoke the whole family");
    let audit_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events \
         WHERE action = 'auth.refresh_reuse_detected' AND outcome = 'denied' \
           AND resource_id = $1",
    )
    .bind(original.session_id.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(
        audit_count, 1,
        "exactly one denial audit event must be appended"
    );
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn mobile_pkce_exchange_is_single_use_and_verifier_bound() -> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = tokens::pkce_challenge(verifier);
    let redirect_uri = "rantai://auth/callback";
    let code = SessionService::create_mobile_pkce_code(
        &fx.pool,
        fx.tenant_a,
        fx.user_a,
        &challenge,
        redirect_uri,
        "pixel-9",
    )
    .await?;
    assert!(code.starts_with("rpc_"));

    // Wrong verifier and wrong redirect must not consume the code.
    assert!(matches!(
        SessionService::exchange_mobile_pkce_code(
            &fx.pool,
            &code,
            "another-verifier-that-is-43-characters-long-xx",
            redirect_uri
        )
        .await,
        Err(AuthError::InvalidCode)
    ));
    assert!(matches!(
        SessionService::exchange_mobile_pkce_code(&fx.pool, &code, verifier, "rantai://evil").await,
        Err(AuthError::InvalidCode)
    ));

    let pair =
        SessionService::exchange_mobile_pkce_code(&fx.pool, &code, verifier, redirect_uri).await?;
    assert!(pair.access_token.starts_with("rsa_"));
    let principal = SessionService::authenticate_bearer(&fx.pool, &pair.access_token).await?;
    assert_eq!(principal.tenant_id, fx.tenant_a);
    assert_eq!(principal.user_id, fx.user_a);

    assert!(matches!(
        SessionService::exchange_mobile_pkce_code(&fx.pool, &code, verifier, redirect_uri).await,
        Err(AuthError::InvalidCode)
    ));

    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
    let client_kind: String =
        sqlx::query_scalar("SELECT client_kind FROM user_sessions WHERE id = $1")
            .bind(pair.session_id.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    assert_eq!(client_kind, "mobile");
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn tenant_b_cannot_read_or_spoof_tenant_a_sessions() -> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let pair = SessionService::issue_bearer_session(
        &fx.pool,
        fx.tenant_a,
        fx.user_a,
        ClientKind::Web,
        "tenant-a-device",
    )
    .await?;
    let (_, cookie) =
        SessionService::issue_cookie_session(&fx.pool, fx.tenant_a, fx.user_a, "tenant-a-browser")
            .await?;

    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_b, Some(fx.user_b)).await?;
        let leaked_bearer: i64 =
            sqlx::query_scalar("SELECT count(*) FROM user_sessions WHERE id = $1")
                .bind(pair.session_id.as_uuid())
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(
            leaked_bearer, 0,
            "RLS leaked a Tenant A session to Tenant B"
        );
        let cookie_hash = tokens::hash_token(&cookie);
        let leaked_cookie: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT access_hash FROM user_sessions WHERE access_hash = $1")
                .bind(cookie_hash.as_slice())
                .fetch_optional(tx.conn())
                .await?;
        assert!(leaked_cookie.is_none());

        let fake_hash = [7u8; 32];
        let spoof = sqlx::query(
            "INSERT INTO user_sessions \
                (id, tenant_id, user_id, transport, access_hash, access_expires_at) \
             VALUES ($1, $2, $3, 'bearer', $4, now() + interval '15 minutes')",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(fx.user_a.as_uuid())
        .bind(fake_hash.as_slice())
        .execute(tx.conn())
        .await;
        assert!(spoof.is_err(), "RLS WITH CHECK let Tenant B spoof Tenant A");
        tx.rollback().await?;
    }
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
        let own: i64 = sqlx::query_scalar("SELECT count(*) FROM user_sessions WHERE id = $1")
            .bind(pair.session_id.as_uuid())
            .fetch_one(tx.conn())
            .await?;
        assert_eq!(own, 1);
        tx.commit().await?;
    }
    let principal = SessionService::authenticate_bearer(&fx.pool, &pair.access_token).await?;
    assert_eq!(principal.tenant_id, fx.tenant_a);
    let principal = SessionService::authenticate_cookie(&fx.pool, &cookie).await?;
    assert_eq!(principal.tenant_id, fx.tenant_a);
    Ok(())
}

#[test]
fn oidc_constants_match_the_security_contract() {
    assert_eq!(oidc::LEEWAY_SECONDS, 60);
    assert_eq!(tokens::ACCESS_PREFIX, "rsa");
    assert_eq!(tokens::REFRESH_PREFIX, "rsr");
    assert_eq!(tokens::COOKIE_PREFIX, "rsc");
}
