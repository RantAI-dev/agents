//! Single-connection two-tenant PostgreSQL 18 RLS proof + SECURITY DEFINER pre-tenant lookup test.
//!
//! Runs against real Postgres 18 with `max_connections = 1` on `rantai_app` (`NOSUPERUSER NOBYPASSRLS`)
//! so connection reuse across Tenant A and Tenant B is proven not to leak `app.tenant_id`.

mod rbac_audit;
mod schema_invariants;

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use uuid::Uuid;

fn test_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

#[tokio::test]
async fn single_connection_two_tenant_rls_isolation_and_with_check()
-> Result<(), Box<dyn std::error::Error>> {
    let Some((migrator_url, app_url)) = test_urls() else {
        // CI sets DATABASE_URL + MIGRATOR_DATABASE_URL; local runs without Postgres skip cleanly.
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };

    // 1. Apply migrations strictly as rantai_migrator.
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;

    // 2. Connect runtime pool as rantai_app with max_connections = 1 to force physical reuse.
    let app = DbPool::connect(&app_url, 1).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_a = UserId::new();
    let user_b = UserId::new();

    // Seed both tenants in the global tenants directory.
    sqlx::query(
        "INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Tenant A'), ($3, $4, 'Tenant B')",
    )
    .bind(tenant_a.as_uuid())
    .bind(format!("a-{tenant_a}"))
    .bind(tenant_b.as_uuid())
    .bind(format!("b-{tenant_b}"))
    .execute(app.raw_pool())
    .await?;

    let parent_a = Uuid::now_v7();
    let item_a = Uuid::now_v7();
    let parent_b = Uuid::now_v7();
    let item_b = Uuid::now_v7();

    // 3. Tenant A inserts its own parent + child item inside TenantTx.
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO rls_smoke_parents (id, tenant_id, label) VALUES ($1, $2, 'parent-a')",
        )
        .bind(parent_a)
        .bind(tenant_a.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query("INSERT INTO rls_smoke_items (id, tenant_id, parent_id, payload) VALUES ($1, $2, $3, 'secret-a')")
            .bind(item_a)
            .bind(tenant_a.as_uuid())
            .bind(parent_a)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }

    // 4. Tenant B on the SAME single pooled connection inserts its own item, and CANNOT see Tenant A's rows.
    {
        let mut tx = app.begin_tenant(tenant_b, Some(user_b)).await?;
        sqlx::query(
            "INSERT INTO rls_smoke_parents (id, tenant_id, label) VALUES ($1, $2, 'parent-b')",
        )
        .bind(parent_b)
        .bind(tenant_b.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query("INSERT INTO rls_smoke_items (id, tenant_id, parent_id, payload) VALUES ($1, $2, $3, 'secret-b')")
            .bind(item_b)
            .bind(tenant_b.as_uuid())
            .bind(parent_b)
            .execute(tx.conn())
            .await?;

        // Positive control: Tenant B sees its own item.
        let own_payload: Option<String> =
            sqlx::query_scalar("SELECT payload FROM rls_smoke_items WHERE id = $1")
                .bind(item_b)
                .fetch_optional(tx.conn())
                .await?;
        assert_eq!(own_payload.as_deref(), Some("secret-b"));

        // Negative control: Tenant B sees ZERO rows belonging to Tenant A even without a WHERE tenant_id clause.
        let leaked_a: Option<String> =
            sqlx::query_scalar("SELECT payload FROM rls_smoke_items WHERE id = $1")
                .bind(item_a)
                .fetch_optional(tx.conn())
                .await?;
        assert_eq!(leaked_a, None, "RLS failed: Tenant B read Tenant A's row!");

        // WITH CHECK control: Tenant B attempting to INSERT a row tagged with Tenant A's tenant_id MUST fail.
        let spoof_insert = sqlx::query(
            "INSERT INTO rls_smoke_parents (id, tenant_id, label) VALUES ($1, $2, 'spoofed')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_a.as_uuid())
        .execute(tx.conn())
        .await;
        assert!(
            spoof_insert.is_err(),
            "RLS WITH CHECK failed: Tenant B inserted a row under Tenant A!"
        );
        tx.rollback().await?;
    }

    // 5. Re-run Tenant A positive control on the SAME single connection.
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        let own_a: Option<String> =
            sqlx::query_scalar("SELECT payload FROM rls_smoke_items WHERE id = $1")
                .bind(item_a)
                .fetch_optional(tx.conn())
                .await?;
        assert_eq!(own_a.as_deref(), Some("secret-a"));
        tx.commit().await?;
    }

    // 6. Unscoped query on rantai_app with NO set_config returns 0 rows (NULLIF('', '') -> NULL).
    let unscoped_count: i64 = sqlx::query_scalar("SELECT count(*) FROM rls_smoke_items")
        .fetch_one(app.raw_pool())
        .await?;
    assert_eq!(
        unscoped_count, 0,
        "unscoped query must see 0 rows under FORCE RLS"
    );

    // 7. Pre-tenant lookup: direct SELECT on session_lookup is DENIED to rantai_app, while SECURITY DEFINER succeeds.
    let token_hash = format!("hash-{tenant_a}").into_bytes();
    sqlx::query(
        "INSERT INTO session_lookup (token_hash, tenant_id, user_id, expires_at) VALUES ($1, $2, $3, now() + interval '1 hour')",
    )
    .bind(&token_hash)
    .bind(tenant_a.as_uuid())
    .bind(user_a.as_uuid())
    .execute(migrator.raw_pool())
    .await?;

    let direct_select = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM session_lookup")
        .fetch_one(app.raw_pool())
        .await;
    assert!(
        direct_select.is_err(),
        "rantai_app must NOT have direct SELECT on session_lookup"
    );

    let resolved = app.lookup_session_tenant(&token_hash).await?;
    assert_eq!(resolved, Some((tenant_a, user_a)));

    // 8. M1 migration proof: append-only audit_events rejects UPDATE/DELETE & enforces FORCE RLS.
    let audit_id = Uuid::now_v7();
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO audit_events (id, tenant_id, actor_user_id, action, resource_kind, outcome, request_id) \
             VALUES ($1, $2, $3, 'auth.signin', 'session', 'allowed', 'req_m1_audit')",
        )
        .bind(audit_id)
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        let mutate = sqlx::query("UPDATE audit_events SET outcome = 'denied' WHERE id = $1")
            .bind(audit_id)
            .execute(tx.conn())
            .await;
        assert!(
            mutate.is_err(),
            "audit_events must be append-only (UPDATE rejected)"
        );
        tx.rollback().await?;
    }
    {
        let mut tx = app.begin_tenant(tenant_b, Some(user_b)).await?;
        let cross_tenant_audit: i64 =
            sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE id = $1")
                .bind(audit_id)
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(
            cross_tenant_audit, 0,
            "Tenant B must not read Tenant A audit events"
        );
        tx.rollback().await?;
    }

    // 9. M1 token-type confusion proof: refresh token hash cannot resolve as access token.
    let session_id = agents_kernel::SessionId::new();
    let refresh_hash = format!("rsr-{session_id}").into_bytes();
    app.register_session_token(
        &refresh_hash,
        tenant_a,
        user_a,
        session_id,
        "bearer",
        "refresh",
        chrono::Utc::now() + chrono::Duration::hours(1),
    )
    .await?;
    assert_eq!(
        app.lookup_session_token(&refresh_hash, "bearer", "access")
            .await?,
        None,
        "refresh token must NEVER resolve on access token path"
    );
    assert_eq!(
        app.lookup_session_token(&refresh_hash, "cookie", "refresh")
            .await?,
        None,
        "bearer token must NEVER resolve on cookie transport"
    );
    assert_eq!(
        app.lookup_session_token(&refresh_hash, "bearer", "refresh")
            .await?,
        Some((tenant_a, user_a, session_id))
    );
    app.revoke_session_lookups(session_id).await?;
    assert_eq!(
        app.lookup_session_token(&refresh_hash, "bearer", "refresh")
            .await?,
        None
    );

    Ok(())
}
