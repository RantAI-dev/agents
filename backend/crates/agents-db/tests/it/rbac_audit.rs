//! Real PostgreSQL 18 proofs for the M1 RBAC, closure, capability and audit stores.

use std::collections::BTreeSet;
use std::error::Error;

use agents_core::authz::AuthzDecision;
use agents_db::DbPool;
use agents_db::audit::{AuditOutcome, AuditPage, AuditRecordInput, AuditStore};
use agents_db::rbac::{AccessLevel, AuthzRequest, OrgUnitStore, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use uuid::Uuid;

fn test_urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

struct Fixture {
    migrator: DbPool,
    app: DbPool,
    tenant_a: TenantId,
    tenant_b: TenantId,
    user_a: UserId,
    user_b: UserId,
}

async fn fixture() -> Result<Option<Fixture>, Box<dyn Error>> {
    let Some((migrator_url, app_url)) = test_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };

    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let app = DbPool::connect(&app_url, 4).await?;

    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    let user_a = UserId::new();
    let user_b = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $1, 'A'), ($2, $2, 'B')")
        .bind(tenant_a.as_uuid())
        .bind(tenant_b.as_uuid())
        .execute(app.raw_pool())
        .await?;
    for (user, label) in [(user_a, "a"), (user_b, "b")] {
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
            .bind(user.as_uuid())
            .bind(format!("{label}-{user}@example.test"))
            .bind(label)
            .execute(app.raw_pool())
            .await?;
    }

    Ok(Some(Fixture {
        migrator,
        app,
        tenant_a,
        tenant_b,
        user_a,
        user_b,
    }))
}

async fn add_membership(
    app: &DbPool,
    tenant_id: TenantId,
    user_id: UserId,
) -> Result<(), Box<dyn Error>> {
    let mut tx = app.begin_tenant(tenant_id, Some(user_id)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
         VALUES ($1, $2, $3, 'member')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_id.as_uuid())
    .bind(user_id.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

fn request(
    user_id: UserId,
    resource_id: Uuid,
    feature_key: String,
    permission: &str,
    required_level: AccessLevel,
    target_org_unit_id: Option<Uuid>,
) -> AuthzRequest {
    AuthzRequest {
        user_id,
        feature_key,
        permission: permission.to_owned(),
        resource_kind: "agents".to_owned(),
        resource_id,
        required_level,
        target_org_unit_id,
    }
}

#[tokio::test]
async fn closure_hierarchy_scopes_role_and_org_unit_grant() -> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let resource = Uuid::now_v7();
    let (root, engineering, platform, sales) = {
        let mut tx = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
        let root = OrgUnitStore::create_org_unit(&mut tx, None, "Root").await?;
        let engineering = OrgUnitStore::create_org_unit(&mut tx, Some(root), "Engineering").await?;
        let platform =
            OrgUnitStore::create_org_unit(&mut tx, Some(engineering), "Platform").await?;
        let sales = OrgUnitStore::create_org_unit(&mut tx, Some(root), "Sales").await?;

        // Multi-level closure is materialized inside the same TenantTx.
        let depths: Vec<(Uuid, Uuid, i32)> = sqlx::query_as(
            "SELECT ancestor_id, descendant_id, depth FROM org_unit_closure \
             WHERE tenant_id = $1 AND descendant_id = ANY($2) ORDER BY depth DESC",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(vec![platform, sales])
        .fetch_all(tx.conn())
        .await?;
        assert!(depths.contains(&(engineering, platform, 1)));
        assert!(depths.contains(&(root, platform, 2)));
        assert!(depths.contains(&(root, sales, 1)));

        OrgUnitStore::add_member(&mut tx, platform, fx.user_a).await?;
        let ancestors = OrgUnitStore::user_org_unit_ancestors(&mut tx, fx.user_a).await?;
        assert_eq!(
            ancestors.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from([platform, engineering, root])
        );

        let role = RbacStore::create_role(
            &mut tx,
            "platform-admin",
            "Platform Admin",
            &["agents.view".to_owned(), "agents.edit".to_owned()],
        )
        .await?;
        RbacStore::assign_role(&mut tx, fx.user_a, role, Some(engineering)).await?;
        // L5 grant is on Engineering; the user reaches it through Platform's closure ancestors.
        RbacStore::upsert_resource_grant(
            &mut tx,
            "agents",
            resource,
            PrincipalKind::OrgUnit,
            engineering,
            AccessLevel::Edit,
        )
        .await?;
        tx.commit().await?;
        (root, engineering, platform, sales)
    };

    let mut tx = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
    let feature = format!("closure-{}", fx.tenant_a);
    let on_platform = request(
        fx.user_a,
        resource,
        feature.clone(),
        "agents.edit",
        AccessLevel::Edit,
        Some(platform),
    );
    assert_eq!(
        RbacStore::authorize(&mut tx, &on_platform).await?,
        AuthzDecision::Allow
    );
    let on_sales = request(
        fx.user_a,
        resource,
        feature.clone(),
        "agents.edit",
        AccessLevel::Edit,
        Some(sales),
    );
    assert_eq!(
        RbacStore::authorize(&mut tx, &on_sales).await?,
        AuthzDecision::DenyNotFound
    );
    let on_root = request(
        fx.user_a,
        resource,
        feature,
        "agents.edit",
        AccessLevel::Edit,
        Some(root),
    );
    assert_eq!(
        RbacStore::authorize(&mut tx, &on_root).await?,
        AuthzDecision::DenyNotFound
    );
    tx.rollback().await?;
    let _ = engineering;

    Ok(())
}

#[tokio::test]
async fn feature_gates_and_l5_grant_levels() -> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let tenant_feature = format!("tenant-gate-{}", fx.tenant_a);
    let platform_feature = format!("platform-gate-{}", fx.tenant_a);
    let neutral_feature = format!("neutral-{}", fx.tenant_a);
    let resource = Uuid::now_v7();

    {
        let mut tx = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
        let role = RbacStore::create_role(
            &mut tx,
            "member",
            "Member",
            &["agents.view".to_owned(), "agents.edit".to_owned()],
        )
        .await?;
        RbacStore::assign_role(&mut tx, fx.user_a, role, None).await?;
        RbacStore::set_tenant_feature(&mut tx, &tenant_feature, false).await?;
        tx.commit().await?;
    }
    // rantai_app only has SELECT on the global L1 table, so the gate is set as migrator.
    sqlx::query(
        "INSERT INTO platform_settings (feature_key, is_enabled) VALUES ($1, false) \
         ON CONFLICT (feature_key) DO UPDATE SET is_enabled = false",
    )
    .bind(&platform_feature)
    .execute(fx.migrator.raw_pool())
    .await?;

    let mut tx = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
    assert_eq!(
        RbacStore::authorize(
            &mut tx,
            &request(
                fx.user_a,
                resource,
                tenant_feature.clone(),
                "agents.edit",
                AccessLevel::Edit,
                None,
            )
        )
        .await?,
        AuthzDecision::DenyForbidden
    );
    assert_eq!(
        RbacStore::authorize(
            &mut tx,
            &request(
                fx.user_a,
                resource,
                platform_feature,
                "agents.edit",
                AccessLevel::Edit,
                None,
            )
        )
        .await?,
        AuthzDecision::DenyForbidden
    );

    RbacStore::set_tenant_feature(&mut tx, &tenant_feature, true).await?;

    // No grant at all: view gate fails → 404-style decision.
    let read = || {
        request(
            fx.user_a,
            resource,
            neutral_feature.clone(),
            "agents.view",
            AccessLevel::View,
            None,
        )
    };
    let edit = || {
        request(
            fx.user_a,
            resource,
            neutral_feature.clone(),
            "agents.edit",
            AccessLevel::Edit,
            None,
        )
    };
    assert_eq!(
        RbacStore::authorize(&mut tx, &edit()).await?,
        AuthzDecision::DenyNotFound
    );

    RbacStore::upsert_resource_grant(
        &mut tx,
        "agents",
        resource,
        PrincipalKind::User,
        fx.user_a.as_uuid(),
        AccessLevel::View,
    )
    .await?;
    assert_eq!(
        RbacStore::authorize(&mut tx, &read()).await?,
        AuthzDecision::Allow
    );
    assert_eq!(
        RbacStore::authorize(&mut tx, &edit()).await?,
        AuthzDecision::DenyForbidden
    );

    RbacStore::upsert_resource_grant(
        &mut tx,
        "agents",
        resource,
        PrincipalKind::User,
        fx.user_a.as_uuid(),
        AccessLevel::Edit,
    )
    .await?;
    assert_eq!(
        RbacStore::authorize(&mut tx, &edit()).await?,
        AuthzDecision::Allow
    );
    tx.commit().await?;

    Ok(())
}

#[tokio::test]
async fn cross_tenant_rbac_isolation() -> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let resource = Uuid::now_v7();
    let (unit, role, grant, own_unit) = {
        let mut tx_a = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
        let unit = OrgUnitStore::create_org_unit(&mut tx_a, None, "A unit").await?;
        let role =
            RbacStore::create_role(&mut tx_a, "a-role", "A Role", &["agents.view".to_owned()])
                .await?;
        let grant = RbacStore::upsert_resource_grant(
            &mut tx_a,
            "agents",
            resource,
            PrincipalKind::User,
            fx.user_a.as_uuid(),
            AccessLevel::Edit,
        )
        .await?;
        tx_a.commit().await?;

        let mut tx_b = fx.app.begin_tenant(fx.tenant_b, Some(fx.user_b)).await?;
        let own_unit = OrgUnitStore::create_org_unit(&mut tx_b, None, "B unit").await?;
        tx_b.commit().await?;
        (unit, role, grant, own_unit)
    };

    let mut tx_b = fx.app.begin_tenant(fx.tenant_b, Some(fx.user_b)).await?;
    for (table, id) in [
        ("org_units", unit),
        ("org_roles", role),
        ("resource_grants", grant),
    ] {
        let query = format!("SELECT count(*) FROM {table} WHERE id = $1");
        let visible: i64 = sqlx::query_scalar(&query)
            .bind(id)
            .fetch_one(tx_b.conn())
            .await?;
        assert_eq!(visible, 0, "Tenant B must not see Tenant A's {table}");
    }
    let own: i64 = sqlx::query_scalar("SELECT count(*) FROM org_units WHERE id = $1")
        .bind(own_unit)
        .fetch_one(tx_b.conn())
        .await?;
    assert_eq!(own, 1, "positive control: Tenant B sees its own unit");

    let req = request(
        fx.user_a,
        resource,
        format!("iso-{}", fx.tenant_b),
        "agents.edit",
        AccessLevel::Edit,
        Some(unit),
    );
    assert_eq!(
        RbacStore::authorize(&mut tx_b, &req).await?,
        AuthzDecision::DenyNotFound
    );
    tx_b.rollback().await?;

    Ok(())
}

#[tokio::test]
async fn authz_epoch_bumps_and_capabilities_reflect_it() -> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let enabled = format!("cap-on-{}", fx.tenant_a);
    let disabled = format!("cap-off-{}", fx.tenant_a);
    let platform_key = format!("cap-platform-{}", fx.tenant_a);
    sqlx::query(
        "INSERT INTO platform_settings (feature_key, is_enabled) VALUES ($1, true) \
         ON CONFLICT (feature_key) DO UPDATE SET is_enabled = true",
    )
    .bind(&platform_key)
    .execute(fx.migrator.raw_pool())
    .await?;
    add_membership(&fx.app, fx.tenant_a, fx.user_a).await?;

    let mut tx = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
    RbacStore::set_tenant_feature(&mut tx, &enabled, true).await?;
    RbacStore::set_tenant_feature(&mut tx, &disabled, false).await?;
    let role = RbacStore::create_role(
        &mut tx,
        "analyst",
        "Analyst",
        &["chat.use".to_owned(), "agents.view".to_owned()],
    )
    .await?;
    RbacStore::assign_role(&mut tx, fx.user_a, role, None).await?;

    let caps = RbacStore::compute_capabilities(&mut tx, fx.user_a).await?;
    assert_eq!(caps.tenant_id, fx.tenant_a);
    assert_eq!(caps.user_id, fx.user_a);
    assert_eq!(caps.authz_epoch, 1);
    assert_eq!(caps.features.get(&enabled), Some(&true));
    assert_eq!(caps.features.get(&disabled), Some(&false));
    assert_eq!(caps.features.get(&platform_key), Some(&true));
    assert!(caps.permissions.contains(&"chat.use".to_owned()));

    assert_eq!(RbacStore::bump_authz_epoch(&mut tx, fx.user_a).await?, 2);
    assert_eq!(RbacStore::bump_authz_epoch(&mut tx, fx.user_a).await?, 3);
    let caps = RbacStore::compute_capabilities(&mut tx, fx.user_a).await?;
    assert_eq!(caps.authz_epoch, 3);
    tx.commit().await?;

    Ok(())
}

#[tokio::test]
async fn audit_pagination_is_deterministic_and_cross_tenant_safe() -> Result<(), Box<dyn Error>> {
    let Some(fx) = fixture().await? else {
        return Ok(());
    };
    let prefix = format!("req-%-{}", fx.tenant_a);
    for i in 0..7 {
        let mut tx = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
        AuditStore::record(
            &mut tx,
            &AuditRecordInput {
                actor_user_id: Some(fx.user_a),
                action: "rbac.role.assign".to_owned(),
                resource_kind: "role".to_owned(),
                resource_id: Some(Uuid::now_v7()),
                outcome: AuditOutcome::Allowed,
                ip_addr: None,
                request_id: format!("req-{i}-{}", fx.tenant_a),
                metadata: serde_json::json!({"i": i}),
            },
        )
        .await?;
        tx.commit().await?;
    }

    let mut tx = fx.app.begin_tenant(fx.tenant_a, Some(fx.user_a)).await?;
    let expected: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM audit_events WHERE request_id LIKE $1 \
         ORDER BY occurred_at DESC, id DESC",
    )
    .bind(&prefix)
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(expected.len(), 7);

    let mut cursor = None;
    let mut collected = Vec::new();
    let mut last_timestamp = None;
    loop {
        let page: AuditPage = AuditStore::list_page(&mut tx, 3, cursor).await?;
        for row in &page.data {
            assert!(row.occurred_at.ends_with('Z'));
            assert!(row.outcome == AuditOutcome::Allowed);
            if let Some(previous) = last_timestamp {
                assert!(row.occurred_at <= previous);
            }
            last_timestamp = Some(row.occurred_at.clone());
        }
        collected.extend(page.data.into_iter().map(|row| row.id));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(
        collected, expected,
        "pagination must have zero skips/duplicates"
    );
    tx.rollback().await?;

    let mut tx_b = fx.app.begin_tenant(fx.tenant_b, Some(fx.user_b)).await?;
    let foreign: AuditPage = AuditStore::list_page(&mut tx_b, 10, None).await?;
    assert!(foreign.data.is_empty());
    assert_eq!(foreign.next_cursor, None);
    tx_b.rollback().await?;

    Ok(())
}
