//! Live PostgreSQL 18 contract tests for Slice P2-C: Prisms CRUD/versions/public links,
//! Agents + MCP approval verification, billing credits/checkout idempotency, Midtrans
//! settlement deduplication, and GDPR erasure under legal hold.
//!
//! Every assertion runs through the real axum router on `rantai_app` (`NOSUPERUSER NOBYPASSRLS`),
//! so cross-tenant and ungranted access must fail at the authorization layer.

use std::error::Error;
use std::sync::Arc;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::audit::AuditStore;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::routes_prisms_billing::dto::{
    AgentsPage, ApprovalDto, CheckoutResponse, CreditsResponse, ErasureResponse, PrismDetailDto,
    PrismDto, PrismsPage, PublicLinkResponse, VerifyApprovalRequest, VerifyApprovalResponse,
};
use agents_server::{AppState, build_router_and_openapi};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const SERVER_KEY: &str = "test-server-key";
const WEBHOOK_ORDER: &str = "p2c-webhook-order-0001";
const SIGNATURE: &str = "cc63cca11ecc673b7e84103c33d2faea2b0fb6e1f5d9ad800a1deac903061b29ba349c668a006f7bcce2af16acee7a10d429fa8625c2aab565b469788b4d9c3d";

fn urls() -> Option<(String, String)> {
    let migrator = std::env::var("MIGRATOR_DATABASE_URL").ok()?;
    let app = std::env::var("DATABASE_URL").ok()?;
    Some((migrator, app))
}

fn request(
    method: Method,
    uri: impl AsRef<str>,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<Request<Body>, Box<dyn Error>> {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri.as_ref())
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let bytes = body
        .map(|value| serde_json::to_vec(&value))
        .transpose()?
        .unwrap_or_default();
    Ok(builder.body(Body::from(bytes))?)
}

async fn json_body(response: Response) -> Result<Value, Box<dyn Error>> {
    Ok(serde_json::from_slice(
        &response.into_body().collect().await?.to_bytes(),
    )?)
}

async fn parse<T: serde::de::DeserializeOwned>(response: Response) -> Result<T, Box<dyn Error>> {
    let value = json_body(response).await?;
    Ok(serde_json::from_value(value)?)
}

#[tokio::test]
async fn p2c_prisms_agents_billing_mcp_and_erasure_routes() -> Result<(), Box<dyn Error>> {
    let Some((migrator_url, app_url)) = urls() else {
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

    sqlx::query(
        "INSERT INTO tenants (id, slug, name) VALUES \
           ($1, $2, 'P2C-A'), ($3, $4, 'P2C-B')",
    )
    .bind(tenant_a.as_uuid())
    .bind(format!("p2c-a-{tenant_a}"))
    .bind(tenant_b.as_uuid())
    .bind(format!("p2c-b-{tenant_b}"))
    .execute(migrator.raw_pool())
    .await?;
    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES \
           ($1, $2, 'P2C Admin A'), ($3, $4, 'P2C Member A'), ($5, $6, 'P2C Admin B')",
    )
    .bind(admin_a.as_uuid())
    .bind(format!("p2c-admin-a-{admin_a}@example.test"))
    .bind(member_a.as_uuid())
    .bind(format!("p2c-member-a-{member_a}@example.test"))
    .bind(admin_b.as_uuid())
    .bind(format!("p2c-admin-b-{admin_b}@example.test"))
    .execute(migrator.raw_pool())
    .await?;

    // Tenant A: admin holds a wildcard role; member has only tenant.view plus a tenant grant.
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        for (uid, slug) in [(admin_a, "admin"), (member_a, "member")] {
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant_a.as_uuid())
            .bind(uid.as_uuid())
            .bind(slug)
            .execute(tx.conn())
            .await?;
        }
        let admin_role =
            RbacStore::create_role(&mut tx, "admin", "Tenant Admin", &["*".to_owned()]).await?;
        RbacStore::assign_role(&mut tx, admin_a, admin_role, None).await?;
        let member_role =
            RbacStore::create_role(&mut tx, "member", "Member", &["tenant.view".to_owned()])
                .await?;
        RbacStore::assign_role(&mut tx, member_a, member_role, None).await?;
        for uid in [admin_a, member_a] {
            RbacStore::upsert_resource_grant(
                &mut tx,
                "tenant",
                tenant_a.as_uuid(),
                PrincipalKind::User,
                uid.as_uuid(),
                AccessLevel::Admin,
            )
            .await?;
        }
        tx.commit().await?;
    }
    // Tenant B admin has a wildcard role in Tenant B only.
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
            RbacStore::create_role(&mut tx, "admin", "Tenant Admin", &["*".to_owned()]).await?;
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

    let admin_a_token =
        SessionService::issue_bearer_session(&pool, tenant_a, admin_a, ClientKind::Mobile, "ios")
            .await?
            .access_token;
    let member_a_token = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        member_a,
        ClientKind::Mobile,
        "android",
    )
    .await?
    .access_token;
    let admin_b_token =
        SessionService::issue_bearer_session(&pool, tenant_b, admin_b, ClientKind::Mobile, "ios")
            .await?
            .access_token;

    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        midtrans_server_key: Some(Arc::from(SERVER_KEY)),
        ..AppState::default()
    });

    // ---- OpenAPI surface ------------------------------------------------------------------------
    for path in [
        "/v1/prisms",
        "/v1/prisms/{id}",
        "/v1/prisms/{id}/versions",
        "/v1/prisms/{id}/public-links",
        "/v1/agents",
        "/v1/agents/{id}",
        "/v1/mcp/approvals/verify",
        "/v1/billing/credits",
        "/v1/billing/checkout",
        "/v1/webhooks/midtrans",
        "/v1/admin/erasure",
    ] {
        assert!(
            openapi.paths.paths.contains_key(path),
            "missing OpenAPI path {path}"
        );
    }

    // ---- Prism creation / version / public link / strict 404 -----------------------------------
    let create_body = json!({
        "kind": "html",
        "title": "P2C Prism",
        "entryFile": "index.html",
        "files": [{
            "path": "index.html",
            "contentType": "text/html",
            "sizeBytes": 40,
            "sha256Hex": "a".repeat(64)
        }]
    });
    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/prisms",
            Some(&admin_a_token),
            Some(create_body),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let created: PrismDto = parse(res).await?;
    let prism_id = created.id;
    assert_eq!(created.latest_version, 1);
    assert_eq!(created.kind, "html");

    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        let keys: Vec<String> = sqlx::query_scalar(
            "SELECT manifest_object_key FROM prism_versions WHERE tenant_id = $1 AND prism_id = $2",
        )
        .bind(tenant_a.as_uuid())
        .bind(prism_id)
        .fetch_all(tx.conn())
        .await?;
        assert_eq!(keys.len(), 1);
        let expected = format!("{tenant_a}/prisms/{prism_id}/v1/manifest.json");
        assert_eq!(keys.first().map(String::as_str), Some(expected.as_str()));
        tx.commit().await?;
    }

    let prism_uri = format!("/v1/prisms/{prism_id}");
    for (token, label) in [
        (Some(admin_a_token.as_str()), "admin a"),
        (Some(member_a_token.as_str()), "member a"),
        (Some(admin_b_token.as_str()), "admin b"),
        (None, "anonymous"),
    ] {
        let res = app
            .clone()
            .oneshot(request(Method::GET, &prism_uri, token, None)?)
            .await?;
        match label {
            "admin a" => assert_eq!(res.status(), StatusCode::OK, "{label}"),
            "anonymous" => assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{label}"),
            _ => assert_eq!(res.status(), StatusCode::NOT_FOUND, "{label}"),
        }
    }
    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            &prism_uri,
            Some(&admin_a_token),
            None,
        )?)
        .await?;
    let detail: PrismDetailDto = parse(res).await?;
    assert_eq!(detail.versions.len(), 1);

    let version_body = json!({
        "baseHtml": "<main><h1 data-rid=\"title\">old</h1></main>",
        "patch": [{ "rid": "title", "replaceInnerHtml": "<em>new</em>" }]
    });
    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("{prism_uri}/versions"),
            Some(&admin_a_token),
            Some(version_body),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let value = json_body(res).await?;
    assert_eq!(
        value.get("version").and_then(Value::as_i64),
        Some(2),
        "version must be immutable version + 1"
    );
    for (token, expected) in [
        (Some(member_a_token.as_str()), StatusCode::NOT_FOUND),
        (Some(admin_b_token.as_str()), StatusCode::NOT_FOUND),
    ] {
        let res = app
            .clone()
            .oneshot(request(
                Method::POST,
                format!("{prism_uri}/versions"),
                token,
                Some(json!({})),
            )?)
            .await?;
        assert_eq!(res.status(), expected);
    }

    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("{prism_uri}/public-links"),
            Some(&admin_a_token),
            Some(json!({ "ttlSeconds": 3600 })),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let link: PublicLinkResponse = parse(res).await?;
    assert_eq!(link.token.len(), 43, "256-bit base64url token");
    assert_eq!(link.version, 2);
    {
        let hashes: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT token_hash FROM prism_public_links WHERE tenant_id = $1 AND prism_id = $2",
        )
        .bind(tenant_a.as_uuid())
        .bind(prism_id)
        .fetch_all(migrator.raw_pool())
        .await?;
        assert_eq!(hashes.len(), 1, "only the hash is stored");
        let stored: [u8; 32] = match hashes.first().and_then(|v| v.as_slice().try_into().ok()) {
            Some(value) => value,
            None => return Err("public-link hash must be 32 bytes".into()),
        };
        assert!(
            agents_prism::verify_public_share_token(&link.token, &stored),
            "stored hash must match the returned 256-bit token"
        );
    }
    for token in [member_a_token.as_str(), admin_b_token.as_str()] {
        let res = app
            .clone()
            .oneshot(request(
                Method::POST,
                format!("{prism_uri}/public-links"),
                Some(token),
                Some(json!({})),
            )?)
            .await?;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/prisms",
            Some(&admin_a_token),
            None,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let page: PrismsPage = parse(res).await?;
    assert!(page.data.iter().any(|p| p.id == prism_id));

    // ---- Agents and strict 404 isolation -------------------------------------------------------
    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/agents",
            Some(&admin_a_token),
            Some(json!({ "name": "P2C Agent", "riskTier": "medium" })),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let agent_value = json_body(res).await?;
    let agent_id = match agent_value.get("id").and_then(Value::as_str) {
        Some(id) => Uuid::parse_str(id)?,
        None => return Err("agent response has no id".into()),
    };
    let agent_uri = format!("/v1/agents/{agent_id}");
    for (token, expected) in [
        (Some(admin_a_token.as_str()), StatusCode::OK),
        (Some(member_a_token.as_str()), StatusCode::NOT_FOUND),
        (Some(admin_b_token.as_str()), StatusCode::NOT_FOUND),
    ] {
        let res = app
            .clone()
            .oneshot(request(Method::GET, &agent_uri, token, None)?)
            .await?;
        assert_eq!(res.status(), expected);
    }
    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/agents",
            Some(&admin_a_token),
            None,
        )?)
        .await?;
    let agents: AgentsPage = parse(res).await?;
    assert!(agents.data.iter().any(|a| a.id == agent_id));

    // ---- H1-hardened MCP approvals: server-stored, actor-scoped, single-use --------------------
    let server_id = Uuid::now_v7();
    let schema_sha = "a".repeat(64);
    let args = json!({ "recordId": "rec-1" });
    let mint_res = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/mcp/approvals",
            Some(&admin_a_token),
            Some(json!({
                "serverId": server_id,
                "toolName": "read_record",
                "resourceVersion": 1,
                "toolSchemaSha256": schema_sha,
                "args": args,
                "ttlSeconds": 120
            })),
        )?)
        .await?;
    assert_eq!(mint_res.status(), StatusCode::CREATED);
    let minted: ApprovalDto = parse(mint_res).await?;

    // Wrong tool name must be rejected (and NOT consume the approval).
    let wrong_tool = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/mcp/approvals/verify",
            Some(&admin_a_token),
            Some(serde_json::to_value(VerifyApprovalRequest {
                approval_id: minted.approval_id,
                server_id,
                tool_name: "delete_record".to_owned(),
                resource_version: 1,
                tool_schema_sha256: schema_sha.clone(),
                args: args.clone(),
            })?),
        )?)
        .await?;
    assert_eq!(wrong_tool.status(), StatusCode::FORBIDDEN);

    // Different actor in the same tenant cannot verify admin_a's approval (RLS actor_user_id).
    let cross_actor = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/mcp/approvals/verify",
            Some(&member_a_token),
            Some(serde_json::to_value(VerifyApprovalRequest {
                approval_id: minted.approval_id,
                server_id,
                tool_name: "read_record".to_owned(),
                resource_version: 1,
                tool_schema_sha256: schema_sha.clone(),
                args: args.clone(),
            })?),
        )?)
        .await?;
    assert_eq!(cross_actor.status(), StatusCode::FORBIDDEN);

    // Valid first verification succeeds and consumes the approval atomically.
    let valid_verify = VerifyApprovalRequest {
        approval_id: minted.approval_id,
        server_id,
        tool_name: "read_record".to_owned(),
        resource_version: 1,
        tool_schema_sha256: schema_sha.clone(),
        args: args.clone(),
    };
    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/mcp/approvals/verify",
            Some(&admin_a_token),
            Some(serde_json::to_value(&valid_verify)?),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let verified: VerifyApprovalResponse = parse(res).await?;
    assert!(verified.verified);

    // Replaying the exact same consumed approval must be rejected (403).
    let replay_consumed = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/mcp/approvals/verify",
            Some(&admin_a_token),
            Some(serde_json::to_value(&valid_verify)?),
        )?)
        .await?;
    assert_eq!(
        replay_consumed.status(),
        StatusCode::FORBIDDEN,
        "consumed MCP approval must be single-use"
    );

    // ---- Credits + idempotent checkout (M2 payload binding) ------------------------------------
    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/billing/credits",
            Some(&admin_a_token),
            None,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let credits: CreditsResponse = parse(res).await?;
    assert_eq!(credits.total_remaining, 0);

    let checkout_body = json!({ "kind": "topup", "credits": 100 });
    let no_key = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/billing/checkout",
            Some(&admin_a_token),
            Some(checkout_body.clone()),
        )?)
        .await?;
    assert_eq!(no_key.status(), StatusCode::BAD_REQUEST);

    let mut first = request(
        Method::POST,
        "/v1/billing/checkout",
        Some(&admin_a_token),
        Some(checkout_body.clone()),
    )?;
    first
        .headers_mut()
        .insert("idempotency-key", "p2c-idem-1".parse()?);
    let res = app.clone().oneshot(first).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let first_order: CheckoutResponse = parse(res).await?;
    assert_eq!(first_order.amount.amount, 3000);
    assert_eq!(first_order.credits_granted, 100);

    let mut replay = request(
        Method::POST,
        "/v1/billing/checkout",
        Some(&admin_a_token),
        Some(checkout_body),
    )?;
    replay
        .headers_mut()
        .insert("idempotency-key", "p2c-idem-1".parse()?);
    let res = app.clone().oneshot(replay).await?;
    assert_eq!(res.status(), StatusCode::OK);
    let replayed_order: CheckoutResponse = parse(res).await?;
    assert_eq!(replayed_order.order_id, first_order.order_id);

    // M2 proof: reusing the same Idempotency-Key with a different payload must be rejected.
    let mut mismatch = request(
        Method::POST,
        "/v1/billing/checkout",
        Some(&admin_a_token),
        Some(json!({ "kind": "topup", "credits": 500 })),
    )?;
    mismatch
        .headers_mut()
        .insert("idempotency-key", "p2c-idem-1".parse()?);
    let res = app.clone().oneshot(mismatch).await?;
    assert_eq!(
        res.status(),
        StatusCode::BAD_REQUEST,
        "idempotency replay with mutated payload must fail"
    );

    let order_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM payment_orders WHERE external_order_id = $1")
            .bind(&first_order.external_order_id)
            .fetch_one(migrator.raw_pool())
            .await?;
    assert_eq!(
        order_count, 1,
        "idempotency must not create a duplicate order"
    );

    // ---- H2 + M1 Midtrans webhook: signature, status_code=200, amount check, 10-way race -------
    sqlx::query(
        "INSERT INTO payment_orders \
           (id, tenant_id, external_order_id, amount_idr, credits_granted, status) \
         VALUES ($1, $2, $3, 3000, 100, 'pending') \
         ON CONFLICT (external_order_id) DO UPDATE SET \
           tenant_id = EXCLUDED.tenant_id, \
           amount_idr = 3000, credits_granted = 100, status = 'pending'",
    )
    .bind(Uuid::now_v7())
    .bind(tenant_a.as_uuid())
    .bind(WEBHOOK_ORDER)
    .execute(migrator.raw_pool())
    .await?;
    sqlx::query(
        "DELETE FROM payment_events WHERE order_id = \
           (SELECT id FROM payment_orders WHERE external_order_id = $1)",
    )
    .bind(WEBHOOK_ORDER)
    .execute(migrator.raw_pool())
    .await?;

    let webhook_body = |status: &str, signature: &str| {
        json!({
            "orderId": WEBHOOK_ORDER,
            "transactionStatus": status,
            "statusCode": "200",
            "grossAmount": "3000",
            "fraudStatus": "accept",
            "signatureKey": signature
        })
    };
    let bad = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/webhooks/midtrans",
            None,
            Some(webhook_body("capture", "deadbeef")),
        )?)
        .await?;
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    // M1 proof: signed status_code "201" spoofed with transactionStatus "settlement" must reject.
    let sig_201 = agents_billing::midtrans::compute_midtrans_signature(
        WEBHOOK_ORDER,
        "201",
        "3000",
        SERVER_KEY,
    );
    let spoof_201 = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/webhooks/midtrans",
            None,
            Some(json!({
                "orderId": WEBHOOK_ORDER,
                "transactionStatus": "settlement",
                "statusCode": "201",
                "grossAmount": "3000",
                "signatureKey": sig_201
            })),
        )?)
        .await?;
    assert_eq!(spoof_201.status(), StatusCode::BAD_REQUEST);

    // M1 proof: underpaid grossAmount with valid signature must be rejected.
    let sig_underpay = agents_billing::midtrans::compute_midtrans_signature(
        WEBHOOK_ORDER,
        "200",
        "100",
        SERVER_KEY,
    );
    let underpay = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/webhooks/midtrans",
            None,
            Some(json!({
                "orderId": WEBHOOK_ORDER,
                "transactionStatus": "settlement",
                "statusCode": "200",
                "grossAmount": "100",
                "signatureKey": sig_underpay
            })),
        )?)
        .await?;
    assert_eq!(underpay.status(), StatusCode::BAD_REQUEST);

    let (fail_closed, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    });
    let res = fail_closed
        .oneshot(request(
            Method::POST,
            "/v1/webhooks/midtrans",
            None,
            Some(webhook_body("capture", SIGNATURE)),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);

    // H2 concurrency proof: fire 10 parallel capture/settlement webhooks simultaneously and
    // assert atomic single-transaction settlement credits the tenant EXACTLY ONCE.
    let mut race = tokio::task::JoinSet::new();
    for idx in 0..10usize {
        let app_clone = app.clone();
        let status = if idx % 2 == 0 {
            "capture"
        } else {
            "settlement"
        };
        let body = webhook_body(status, SIGNATURE);
        race.spawn(async move {
            let req = request(Method::POST, "/v1/webhooks/midtrans", None, Some(body))
                .map_err(|e| e.to_string())?;
            let Ok(res) = app_clone.oneshot(req).await;
            Ok::<StatusCode, String>(res.status())
        });
    }
    while let Some(joined) = race.join_next().await {
        let status = joined??;
        assert_eq!(status, StatusCode::OK, "concurrent webhook must succeed");
    }
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        let grants: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT initial_credits, remaining_credits FROM credit_grants \
             WHERE tenant_id = $1 AND bucket_kind = 'topup'",
        )
        .bind(tenant_a.as_uuid())
        .fetch_all(tx.conn())
        .await?;
        assert_eq!(
            grants.len(),
            1,
            "10 parallel capture/settlement webhooks must credit EXACTLY ONCE"
        );
        assert_eq!(grants.first().map(|g| g.0), Some(100));
        assert_eq!(grants.first().map(|g| g.1), Some(100));
        tx.commit().await?;
    }
    let res = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/billing/credits",
            Some(&admin_a_token),
            None,
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let after: CreditsResponse = parse(res).await?;
    assert_eq!(after.topup_remaining, 100);
    assert_eq!(after.total_remaining, 100);
    let event_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM payment_events WHERE order_id = \
           (SELECT id FROM payment_orders WHERE external_order_id = $1)",
    )
    .bind(WEBHOOK_ORDER)
    .fetch_one(migrator.raw_pool())
    .await?;
    assert_eq!(
        event_count, 1,
        "capture+accept and settlement share the settled key"
    );

    // ---- GDPR erasure: legal hold veto then grace transition ------------------------------------
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        sqlx::query(
            "INSERT INTO tenant_retention_policies \
               (tenant_id, retention_days, legal_hold, erasure_state) \
             VALUES ($1, 365, true, 'active')",
        )
        .bind(tenant_a.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let erasure_uri = "/v1/admin/erasure";
    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            erasure_uri,
            Some(&admin_a_token),
            Some(json!({})),
        )?)
        .await?;
    assert_eq!(
        res.status(),
        StatusCode::CONFLICT,
        "legal hold is an absolute veto"
    );

    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            erasure_uri,
            Some(&member_a_token),
            Some(json!({})),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        sqlx::query("UPDATE tenant_retention_policies SET legal_hold = false WHERE tenant_id = $1")
            .bind(tenant_a.as_uuid())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            erasure_uri,
            Some(&admin_a_token),
            Some(json!({})),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let erasure: ErasureResponse = parse(res).await?;
    assert_eq!(erasure.state, "grace");
    {
        let mut tx = pool.begin_tenant(tenant_a, Some(admin_a)).await?;
        let row: Option<(String, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
            "SELECT erasure_state, erasure_requested_at \
             FROM tenant_retention_policies WHERE tenant_id = $1",
        )
        .bind(tenant_a.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
        assert_eq!(
            row.as_ref().map(|r| r.0.as_str()),
            Some("grace"),
            "erasure state must persist"
        );
        assert!(
            row.and_then(|r| r.1).is_some(),
            "grace clock must be recorded"
        );
        let page = AuditStore::list_page(&mut tx, 200, None).await?;
        assert!(
            page.data
                .iter()
                .any(|event| event.action == "admin.erasure.requested"),
            "erasure request must be audited"
        );
        tx.commit().await?;
    }
    let jobs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM jobs WHERE tenant_id = $1 AND kind = 'tenant.erasure'",
    )
    .bind(tenant_a.as_uuid())
    .fetch_one(migrator.raw_pool())
    .await?;
    assert_eq!(jobs, 1, "erasure request must enqueue one job");

    Ok(())
}
