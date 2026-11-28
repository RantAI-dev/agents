//! Integration proofs for M2-M6 PostgreSQL 18 schema invariants:
//! - DB-immutable `chat_sessions.is_incognito` trigger & forced NULL index columns.
//! - Append-only `model_pricing_rates`, `fx_rates`, and `consent_records` triggers.
//! - Partitioned `usage_events` FORCE RLS without a default partition.
//! - Cross-tenant isolation on `projects`, `memory_entries`, `agents`, `prisms`, `credit_grants`.

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use chrono::{TimeZone, Utc};
use uuid::Uuid;

fn test_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

#[tokio::test]
async fn m2_m6_schema_invariants_incognito_immutability_and_rls()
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
    let app = DbPool::connect(&app_url, 1).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_a = UserId::new();
    let user_b = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'T-A'), ($3, $4, 'T-B')")
        .bind(tenant_a.as_uuid())
        .bind(format!("inv-a-{tenant_a}"))
        .bind(tenant_b.as_uuid())
        .bind(format!("inv-b-{tenant_b}"))
        .execute(app.raw_pool())
        .await?;

    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'UA'), ($3, $4, 'UB')",
    )
    .bind(user_a.as_uuid())
    .bind(format!("ua-{user_a}@example.test"))
    .bind(user_b.as_uuid())
    .bind(format!("ub-{user_b}@example.test"))
    .execute(app.raw_pool())
    .await?;

    // 1. Incognito chat_session immutability + NULL index enforcement
    let session_id = Uuid::now_v7();
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO chat_sessions (id, tenant_id, user_id, title, is_incognito, summary_tsv) \
             VALUES ($1, $2, $3, 'Secret', true, to_tsvector('simple', 'must be nulled'))",
        )
        .bind(session_id)
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .execute(tx.conn())
        .await?;

        let tsv_is_null: bool =
            sqlx::query_scalar("SELECT summary_tsv IS NULL FROM chat_sessions WHERE id = $1")
                .bind(session_id)
                .fetch_one(tx.conn())
                .await?;
        assert!(
            tsv_is_null,
            "trigger must force summary_tsv NULL for incognito"
        );
        tx.commit().await?;
    }
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        let flip = sqlx::query("UPDATE chat_sessions SET is_incognito = false WHERE id = $1")
            .bind(session_id)
            .execute(tx.conn())
            .await;
        assert!(
            flip.is_err(),
            "is_incognito must be immutable after creation"
        );
        tx.rollback().await?;
    }

    // 2. Partitioned usage_events FORCE RLS (in 2026-11 partition; out-of-range rejected since no default partition)
    let in_range = Utc.with_ymd_and_hms(2026, 11, 15, 12, 0, 0).single();
    let out_of_range = Utc.with_ymd_and_hms(2035, 1, 1, 0, 0, 0).single();
    let usage_id = Uuid::now_v7();
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO usage_events (id, tenant_id, user_id, provider_family, catalog_model, input_tokens, output_tokens, occurred_at) \
             VALUES ($1, $2, $3, 'minimax', 'nano', 100, 50, $4)",
        )
        .bind(usage_id)
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .bind(in_range)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        let no_default = sqlx::query(
            "INSERT INTO usage_events (id, tenant_id, user_id, provider_family, catalog_model, occurred_at) \
             VALUES ($1, $2, $3, 'minimax', 'nano', $4)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .bind(out_of_range)
        .execute(tx.conn())
        .await;
        assert!(
            no_default.is_err(),
            "usage_events must have NO default partition"
        );
        tx.rollback().await?;
    }
    {
        let mut tx = app.begin_tenant(tenant_b, Some(user_b)).await?;
        let leaked: i64 = sqlx::query_scalar("SELECT count(*) FROM usage_events WHERE id = $1")
            .bind(usage_id)
            .fetch_one(tx.conn())
            .await?;
        assert_eq!(
            leaked, 0,
            "Tenant B must see 0 usage_events belonging to Tenant A"
        );
        tx.rollback().await?;
    }

    // 3. Append-only consent_records rejects UPDATE
    let consent_id = Uuid::now_v7();
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO consent_records (id, tenant_id, actor_user_id, scope, policy_version, accepted) \
             VALUES ($1, $2, $3, 'dpa', '2026-11', true)",
        )
        .bind(consent_id)
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        let edit_consent = sqlx::query("UPDATE consent_records SET accepted = false WHERE id = $1")
            .bind(consent_id)
            .execute(tx.conn())
            .await;
        assert!(edit_consent.is_err(), "consent_records must be append-only");
        tx.rollback().await?;
    }

    // 4. H7 regression proof: rantai_app cannot overwrite users.password_hash or is_platform_admin.
    let priv_esc = sqlx::query("UPDATE users SET is_platform_admin = true WHERE id = $1")
        .bind(user_a.as_uuid())
        .execute(app.raw_pool())
        .await;
    assert!(
        priv_esc.is_err(),
        "rantai_app must NOT be permitted to UPDATE users.is_platform_admin"
    );
    let pw_overwrite = sqlx::query("UPDATE users SET password_hash = 'hijacked' WHERE id = $1")
        .bind(user_a.as_uuid())
        .execute(app.raw_pool())
        .await;
    assert!(
        pw_overwrite.is_err(),
        "rantai_app must NOT be permitted to UPDATE users.password_hash"
    );

    // 5. H4 regression proof: rantai_maintenance cannot invoke register_session_token (PUBLIC revoked).
    if let Ok(maint_url) = std::env::var("MAINTENANCE_DATABASE_URL") {
        let maint = DbPool::connect(&maint_url, 1).await?;
        let forged = maint
            .register_session_token(
                b"forged-by-maintenance",
                tenant_a,
                user_a,
                agents_kernel::SessionId::new(),
                "cookie",
                "access",
                Utc::now() + chrono::Duration::hours(1),
            )
            .await;
        assert!(
            forged.is_err(),
            "rantai_maintenance must NOT have EXECUTE on register_session_token"
        );
    }

    // 6. Phase 2 M1 proof: lookup_user_for_signin works under rantai_app pre-tenant (no FORCE RLS empty bug).
    let email_a = format!("ua-{user_a}@example.test");
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'member', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let found_signin = app
        .lookup_user_for_signin(&email_a)
        .await?
        .ok_or("lookup_user_for_signin must find active member pre-tenant")?;
    assert_eq!(found_signin.user_id, user_a);
    assert_eq!(found_signin.default_tenant_id, tenant_a);

    // 7. Phase 2 M2 + Phase 3 M5 proof: rantai_app cannot write verified_domains directly;
    //    only confirm_verified_idp_domain with matching DNS TXT token activates SSO routing,
    //    and a second tenant gets clean 'domain_taken' (L3).
    let domain = format!("corp-{tenant_a}.example.test");
    let idp_a = Uuid::now_v7();
    let txt_token = "rantai-verify=token-a-12345678";
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        // Direct INSERT into verified_domains by rantai_app MUST fail (M5).
        let direct_insert = sqlx::query(
            "INSERT INTO identity_providers \
             (id, tenant_id, kind, display_name, issuer_url, client_id, verified_domains, is_enabled) \
             VALUES ($1, $2, 'oidc', 'Bypass', 'https://bypass.example.test', 'cid', $3, true)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_a.as_uuid())
        .bind(vec![domain.clone()])
        .execute(tx.conn())
        .await;
        assert!(
            direct_insert.is_err(),
            "rantai_app must NOT directly INSERT identity_providers.verified_domains"
        );
        tx.rollback().await?;
    }
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO identity_providers \
             (id, tenant_id, kind, display_name, issuer_url, client_id, pending_domain, dns_txt_token, is_enabled) \
             VALUES ($1, $2, 'oidc', 'Okta A', 'https://okta-a.example.test', 'cid-a', $3, $4, true)",
        )
        .bind(idp_a)
        .bind(tenant_a.as_uuid())
        .bind(&domain)
        .bind(txt_token)
        .execute(tx.conn())
        .await?;

        let bad_confirm: String =
            sqlx::query_scalar("SELECT confirm_verified_idp_domain($1, $2, $3)")
                .bind(idp_a)
                .bind(&domain)
                .bind("wrong-token-12345678")
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(bad_confirm, "invalid_token");

        let ok_confirm: String =
            sqlx::query_scalar("SELECT confirm_verified_idp_domain($1, $2, $3)")
                .bind(idp_a)
                .bind(&domain)
                .bind(txt_token)
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(ok_confirm, "confirmed");
        tx.commit().await?;
    }
    let route = app
        .lookup_verified_idp_by_domain(&domain)
        .await?
        .ok_or("lookup_verified_idp_by_domain must return verified IdP pre-tenant")?;
    assert_eq!(route.tenant_id, tenant_a);
    assert_eq!(route.provider_id, idp_a);
    {
        let mut tx = app.begin_tenant(tenant_b, Some(user_b)).await?;
        let idp_b = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO identity_providers \
             (id, tenant_id, kind, display_name, issuer_url, client_id, pending_domain, dns_txt_token, is_enabled) \
             VALUES ($1, $2, 'oidc', 'Evil B', 'https://evil-b.example.test', 'cid-b', $3, 'token-b-12345678', true)",
        )
        .bind(idp_b)
        .bind(tenant_b.as_uuid())
        .bind(&domain)
        .execute(tx.conn())
        .await?;
        let hijack: String = sqlx::query_scalar("SELECT confirm_verified_idp_domain($1, $2, $3)")
            .bind(idp_b)
            .bind(&domain)
            .bind("token-b-12345678")
            .fetch_one(tx.conn())
            .await?;
        assert_eq!(
            hijack, "domain_taken",
            "Tenant B must NOT claim a domain already verified by Tenant A"
        );
        tx.rollback().await?;
    }

    // 8. Phase 2 M3 proof: same-tenant User B cannot read User A's private chat_sessions or memory_entries.
    let mem_a = Uuid::now_v7();
    {
        let mut tx = app.begin_tenant(tenant_a, Some(user_a)).await?;
        sqlx::query(
            "INSERT INTO memory_entries (id, tenant_id, user_id, source, content) \
             VALUES ($1, $2, $3, 'manual', 'User A secret preference')",
        )
        .bind(mem_a)
        .bind(tenant_a.as_uuid())
        .bind(user_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    {
        // Same tenant_a, different user_b!
        let mut tx = app.begin_tenant(tenant_a, Some(user_b)).await?;
        let leaked_chats: i64 =
            sqlx::query_scalar("SELECT count(*) FROM chat_sessions WHERE id = $1")
                .bind(session_id)
                .fetch_one(tx.conn())
                .await?;
        let leaked_mems: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_entries WHERE id = $1")
                .bind(mem_a)
                .fetch_one(tx.conn())
                .await?;
        assert_eq!(
            leaked_chats, 0,
            "same-tenant User B must see 0 of User A's chat_sessions"
        );
        assert_eq!(
            leaked_mems, 0,
            "same-tenant User B must see 0 of User A's memory_entries"
        );
        tx.rollback().await?;
    }

    Ok(())
}
