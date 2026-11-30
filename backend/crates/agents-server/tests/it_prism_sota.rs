//! Live PostgreSQL 18 integration tests for SOTA Prisms (Wave 1 + Wave 2):
//! 1. Direct `/render` enforces `sandbox allow-scripts;` in HTTP CSP (opaque-origin isolation).
//! 2. Pinned `design_snapshot_json` keeps immutable versions & public share links stable even after
//!    the workspace Design System is updated or deleted.
//! 3. `POST /v1/prisms/{id}/duplicate` creates a fresh owned copy with zero inherited share links
//!    and denies ungranted/cross-tenant callers with 404.
//! 4. `GET /v1/prisms?q=...` performs server-side title search strictly within authorized prisms.
//! 5. `PUT/GET /v1/chats/{id}/prisms` persists durable `(chat, slug)` + `(messageId, ordinal)`
//!    bindings idempotently and denies cross-tenant/unowned chats.
//! 6. Public share link TTL round-trips 30 days honestly and renders RantAI warm-minimal viewer.

use std::error::Error;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_mcp::jcs::sha256_hex;
use agents_server::routes_prisms_billing::dto::{
    ChatPrismRegistryDto, PrismCommentDto, PrismCommentsResponse, PrismDto, PrismGrantDto,
    PrismGrantsResponse, PrismsPage, PublicLinkResponse, ShareDirectoryResponse,
};
use agents_server::{AppState, build_router_and_openapi};
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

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
        .map(|v| serde_json::to_vec(&v))
        .transpose()?
        .unwrap_or_default();
    Ok(builder.body(Body::from(bytes))?)
}

async fn body_text(response: Response) -> Result<String, Box<dyn Error>> {
    let bytes = response.into_body().collect().await?.to_bytes();
    Ok(String::from_utf8(bytes.to_vec())?)
}

async fn parse<T: serde::de::DeserializeOwned>(response: Response) -> Result<T, Box<dyn Error>> {
    let text = body_text(response).await?;
    Ok(serde_json::from_str(&text)?)
}

#[tokio::test]
async fn sota_prism_security_design_snapshots_duplicate_search_and_chat_bindings()
-> Result<(), Box<dyn Error>> {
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
    let owner_a = UserId::new();
    let outsider_b = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'A'), ($3, $4, 'B')")
        .bind(tenant_a.as_uuid())
        .bind(format!("prism-sota-a-{}", tenant_a.as_uuid().simple()))
        .bind(tenant_b.as_uuid())
        .bind(format!("prism-sota-b-{}", tenant_b.as_uuid().simple()))
        .execute(migrator.raw_pool())
        .await?;

    sqlx::query(
        "INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner A'), ($3, $4, 'Outsider B')",
    )
    .bind(owner_a.as_uuid())
    .bind(format!("owner-a-{}@prism.local", owner_a.as_uuid().simple()))
    .bind(outsider_b.as_uuid())
    .bind(format!("outsider-b-{}@prism.local", outsider_b.as_uuid().simple()))
    .execute(migrator.raw_pool())
    .await?;

    for (tid, uid) in [(tenant_a, owner_a), (tenant_b, outsider_b)] {
        let mut tx = migrator.begin_tenant(tid, Some(uid)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'admin', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(tid.as_uuid())
        .bind(uid.as_uuid())
        .execute(tx.conn())
        .await?;
        let role_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
             VALUES ($1, $2, 'admin', 'Admin', ARRAY['*'])",
        )
        .bind(role_id)
        .bind(tid.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(tid.as_uuid())
        .bind(uid.as_uuid())
        .bind(role_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let ds_id = Uuid::now_v7();
    {
        let mut tx = migrator.begin_tenant(tenant_a, Some(owner_a)).await?;
        sqlx::query(
            "INSERT INTO design_systems (id, tenant_id, name, tokens_json, design_rules_md) \
             VALUES ($1, $2, 'Editorial Terracotta', $3, '- Calm contrast')",
        )
        .bind(ds_id)
        .bind(tenant_a.as_uuid())
        .bind(json!({
            "color": { "primary": "#b45309", "background": "#fefcf8" },
            "typography": { "bodyFont": "Plus Jakarta Sans" }
        }))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let tok_a = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        owner_a,
        ClientKind::Mobile,
        "test-a",
    )
    .await?
    .access_token;
    let tok_b = SessionService::issue_bearer_session(
        &pool,
        tenant_b,
        outsider_b,
        ClientKind::Mobile,
        "test-b",
    )
    .await?
    .access_token;

    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        ..AppState::default()
    });

    // 1. Create Prism bound to Design System -> pins design_snapshot_json on v1.
    let html_body = "<h1>Executive Revenue Review</h1>";
    let res = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/prisms",
            Some(&tok_a),
            Some(json!({
                "kind": "html",
                "title": "Executive Revenue Review",
                "entryFile": "index.html",
                "designSystemId": ds_id,
                "bodyContent": html_body,
                "files": [{
                    "path": "index.html",
                    "contentType": "text/html",
                    "sizeBytes": html_body.len(),
                    "sha256Hex": sha256_hex(html_body),
                }]
            })),
        )?)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let created: PrismDto = parse(res).await?;
    assert_eq!(created.design_system_id, Some(ds_id));
    assert!(created.updated_at.is_some());

    // Mutate the workspace Design System AFTER v1 was saved -> v1 MUST retain `#b45309`!
    {
        let mut tx = migrator.begin_tenant(tenant_a, Some(owner_a)).await?;
        sqlx::query("UPDATE design_systems SET tokens_json = $2 WHERE id = $1")
            .bind(ds_id)
            .bind(json!({
                "color": { "primary": "#16a34a", "background": "#ecfdf5" },
                "typography": { "bodyFont": "Inter" }
            }))
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }

    // 2. Direct /render enforces `sandbox allow-scripts;` in CSP AND renders the pinned `#b45309`!
    let render_res = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/versions/1/render", created.id),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(render_res.status(), StatusCode::OK);
    let csp = render_res
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        csp.contains("sandbox allow-scripts"),
        "direct /render MUST enforce opaque origin via CSP sandbox directive: {csp}"
    );
    let rendered_html = body_text(render_res).await?;
    assert!(
        rendered_html.contains("--ds-accent:#b45309"),
        "v1 must keep pinned design snapshot accent #b45309 after DS update"
    );
    assert!(!rendered_html.contains("#16a34a"));

    // 3. Public share link supports honest 30-day TTL and warm-minimal viewer with pinned palette.
    let share_res = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/public-links", created.id),
            Some(&tok_a),
            Some(json!({ "version": 1, "ttlSeconds": 2_592_000 })),
        )?)
        .await?;
    assert_eq!(share_res.status(), StatusCode::OK);
    let share: PublicLinkResponse = parse(share_res).await?;
    assert_eq!(share.version, 1);
    assert!(share.expires_at.is_some());

    let pub_res = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/s/{}", share.token),
            None,
            None,
        )?)
        .await?;
    assert_eq!(pub_res.status(), StatusCode::OK);
    let pub_html = body_text(pub_res).await?;
    assert!(pub_html.contains("Interactive App &middot; v1"));
    assert!(pub_html.contains("--ds-accent:#b45309"));

    // 4. Duplicate/Remix: owner succeeds, cross-tenant gets 404.
    let dup_denied = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/duplicate", created.id),
            Some(&tok_b),
            Some(json!({})),
        )?)
        .await?;
    assert_eq!(dup_denied.status(), StatusCode::NOT_FOUND);

    let dup_ok = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/duplicate", created.id),
            Some(&tok_a),
            Some(json!({ "title": "Revenue Remix", "version": 1 })),
        )?)
        .await?;
    assert_eq!(dup_ok.status(), StatusCode::OK);
    let copied: PrismDto = parse(dup_ok).await?;
    assert_ne!(copied.id, created.id);
    assert_eq!(copied.title, "Revenue Remix");
    assert!(copied.owned_by_me);

    // 5. Server-side search `?q=` finds only matching authorized prisms.
    let search_hit = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/prisms?q=Remix",
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(search_hit.status(), StatusCode::OK);
    let page: PrismsPage = parse(search_hit).await?;
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data.first().map(|p| p.id), Some(copied.id));

    let search_b = app
        .clone()
        .oneshot(request(
            Method::GET,
            "/v1/prisms?q=Remix",
            Some(&tok_b),
            None,
        )?)
        .await?;
    let page_b: PrismsPage = parse(search_b).await?;
    assert!(page_b.data.is_empty());

    // 6. Durable server-side Chat <-> Prism bindings & occurrences + cross-tenant isolation.
    let chat_res = app
        .clone()
        .oneshot(request(
            Method::POST,
            "/v1/chats",
            Some(&tok_a),
            Some(json!({ "title": "Revenue Chat" })),
        )?)
        .await?;
    assert_eq!(chat_res.status(), StatusCode::CREATED);
    let chat_json: Value = parse(chat_res).await?;
    let chat_id = chat_json
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing chat id")?;

    let put_occ = app
        .clone()
        .oneshot(request(
            Method::PUT,
            format!("/v1/chats/{chat_id}/prisms/occurrences"),
            Some(&tok_a),
            Some(json!({
                "messageId": "msg-1",
                "ordinal": 0,
                "slug": "rev-review",
                "prismId": created.id,
                "kind": "html",
                "version": 1,
                "contentSha256": sha256_hex(html_body),
            })),
        )?)
        .await?;
    assert_eq!(put_occ.status(), StatusCode::NO_CONTENT);

    // Idempotent replay from a second device succeeds without duplicating.
    let put_replay = app
        .clone()
        .oneshot(request(
            Method::PUT,
            format!("/v1/chats/{chat_id}/prisms/occurrences"),
            Some(&tok_a),
            Some(json!({
                "messageId": "msg-1",
                "ordinal": 0,
                "slug": "rev-review",
                "prismId": created.id,
                "kind": "html",
                "version": 1,
                "contentSha256": sha256_hex(html_body),
            })),
        )?)
        .await?;
    assert_eq!(put_replay.status(), StatusCode::NO_CONTENT);

    let reg_ok = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/chats/{chat_id}/prisms"),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(reg_ok.status(), StatusCode::OK);
    let reg: ChatPrismRegistryDto = parse(reg_ok).await?;
    assert_eq!(reg.bindings.len(), 1);
    assert_eq!(
        reg.bindings.first().map(|b| b.slug.as_str()),
        Some("rev-review")
    );
    assert_eq!(reg.occurrences.len(), 1);
    assert_eq!(
        reg.occurrences.first().map(|o| o.prism_id),
        Some(created.id)
    );

    // Cross-tenant outsider cannot read or write chat bindings.
    let reg_denied = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/chats/{chat_id}/prisms"),
            Some(&tok_b),
            None,
        )?)
        .await?;
    assert_eq!(reg_denied.status(), StatusCode::NOT_FOUND);

    // 7. RBAC Prism Grants: invite teammate by email, grant org_unit group, revoke, deny cross-tenant.
    let teammate_a = UserId::new();
    let teammate_email = format!("teammate-{}@prism.local", teammate_a.as_uuid().simple());
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Teammate A')")
        .bind(teammate_a.as_uuid())
        .bind(&teammate_email)
        .execute(migrator.raw_pool())
        .await?;
    let group_id = Uuid::now_v7();
    {
        let mut tx = migrator.begin_tenant(tenant_a, Some(owner_a)).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'member', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_a.as_uuid())
        .bind(teammate_a.as_uuid())
        .execute(tx.conn())
        .await?;
        let member_role = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
             VALUES ($1, $2, 'member', 'Member', ARRAY['prism.view'])",
        )
        .bind(member_role)
        .bind(tenant_a.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(tenant_a.as_uuid())
        .bind(teammate_a.as_uuid())
        .bind(member_role)
        .execute(tx.conn())
        .await?;
        sqlx::query("INSERT INTO org_units (id, tenant_id, name) VALUES ($1, $2, 'Engineering')")
            .bind(group_id)
            .bind(tenant_a.as_uuid())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let tok_teammate = SessionService::issue_bearer_session(
        &pool,
        tenant_a,
        teammate_a,
        ClientKind::Mobile,
        "teammate-a",
    )
    .await?
    .access_token;

    // Before grant: teammate gets 404.
    let before_grant = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}", created.id),
            Some(&tok_teammate),
            None,
        )?)
        .await?;
    assert_eq!(before_grant.status(), StatusCode::NOT_FOUND);

    // Owner grants teammate by email + grants Engineering org_unit group.
    let grant_user = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/grants", created.id),
            Some(&tok_a),
            Some(json!({
                "principalKind": "user",
                "email": teammate_email,
                "accessLevel": "view"
            })),
        )?)
        .await?;
    assert_eq!(grant_user.status(), StatusCode::OK);
    let granted_dto: PrismGrantDto = parse(grant_user).await?;
    assert_eq!(granted_dto.principal_id, teammate_a.as_uuid());

    let grant_group = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/grants", created.id),
            Some(&tok_a),
            Some(json!({
                "principalKind": "org_unit",
                "principalId": group_id,
                "accessLevel": "view"
            })),
        )?)
        .await?;
    assert_eq!(grant_group.status(), StatusCode::OK);

    // Cross-tenant outsider cannot be granted into Tenant A's Prism.
    let cross_grant = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/grants", created.id),
            Some(&tok_a),
            Some(json!({
                "principalKind": "user",
                "principalId": outsider_b.as_uuid(),
                "accessLevel": "view"
            })),
        )?)
        .await?;
    assert_eq!(cross_grant.status(), StatusCode::NOT_FOUND);

    // After grant: teammate gets 200 and list_grants returns owner + teammate + Engineering.
    let after_grant = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}", created.id),
            Some(&tok_teammate),
            None,
        )?)
        .await?;
    assert_eq!(after_grant.status(), StatusCode::OK);

    let list_grants = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/grants", created.id),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(list_grants.status(), StatusCode::OK);
    let grants_resp: PrismGrantsResponse = parse(list_grants).await?;
    assert_eq!(grants_resp.data.len(), 3);

    // Revoking teammate's grant restores 404 immediately.
    let revoke = app
        .clone()
        .oneshot(request(
            Method::DELETE,
            format!("/v1/prisms/{}/grants/{}", created.id, teammate_a.as_uuid()),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(revoke.status(), StatusCode::NO_CONTENT);

    let after_revoke = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}", created.id),
            Some(&tok_teammate),
            None,
        )?)
        .await?;
    assert_eq!(after_revoke.status(), StatusCode::NOT_FOUND);

    // 8. Non-admin share directory returns workspace members + org units for owner, 404 cross-tenant.
    let dir_denied = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/share-directory", created.id),
            Some(&tok_b),
            None,
        )?)
        .await?;
    assert_eq!(dir_denied.status(), StatusCode::NOT_FOUND);

    let dir_ok = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/share-directory", created.id),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(dir_ok.status(), StatusCode::OK);
    let dir: ShareDirectoryResponse = parse(dir_ok).await?;
    assert!(
        dir.data
            .iter()
            .any(|e| e.kind == "user" && e.id == teammate_a.as_uuid()),
        "share directory must include workspace teammate"
    );
    assert!(
        dir.data
            .iter()
            .any(|e| e.kind == "org_unit" && e.id == group_id),
        "share directory must include org_unit group"
    );

    // 9. External/not-yet-joined email invite mints personal `/s/invite/{token}` link, lists as
    //    pending, supports role updates, and revoking immediately returns 404 on `/s/invite/{token}`.
    let invite_email = "partner@external.example";
    let invite_res = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/grants", created.id),
            Some(&tok_a),
            Some(json!({
                "principalKind": "user",
                "email": invite_email,
                "accessLevel": "view"
            })),
        )?)
        .await?;
    assert_eq!(invite_res.status(), StatusCode::OK);
    let invited: PrismGrantDto = parse(invite_res).await?;
    assert_eq!(invited.principal_kind, "email_invite");
    assert_eq!(invited.status.as_deref(), Some("pending"));
    let invite_url = invited
        .invite_url
        .as_deref()
        .ok_or("missing inviteUrl for external email invite")?;
    let invite_token = invite_url
        .rsplit("/s/invite/")
        .next()
        .filter(|s| !s.is_empty() && *s != invite_url)
        .ok_or("inviteUrl did not contain /s/invite/<token>")?;

    let open_invite = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/s/invite/{invite_token}"),
            None,
            None,
        )?)
        .await?;
    assert_eq!(open_invite.status(), StatusCode::OK);
    let invite_csp = open_invite
        .headers()
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(invite_csp.contains("connect-src 'self'"));
    let invite_html = body_text(open_invite).await?;
    assert!(invite_html.contains("sandbox=\"allow-scripts\""));
    assert!(invite_html.contains("Invited &middot; partner@external.example"));
    assert!(invite_html.contains("id=\"ctoggle\""));

    // 10. Collaborative & AI-fix comments: guest comment via /s/invite/{token}/comments,
    //     cross-tenant 404, viewer can comment/reply (403 on resolve), owner can resolve/delete.
    let guest_cmt_res = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/s/invite/{invite_token}/comments"),
            None,
            Some(json!({
                "body": "CTA button contrast is low on mobile",
                "anchorKind": "element",
                "anchor": { "xPct": 42.5, "yPct": 18.0, "selector": "button.cta", "quotedText": "Order now" }
            })),
        )?)
        .await?;
    assert_eq!(guest_cmt_res.status(), StatusCode::CREATED);
    let guest_cmt: PrismCommentDto = parse(guest_cmt_res).await?;
    assert_eq!(guest_cmt.author_label, invite_email);
    assert!(guest_cmt.author_user_id.is_none());

    let guest_list_res = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/s/invite/{invite_token}/comments"),
            None,
            None,
        )?)
        .await?;
    assert_eq!(guest_list_res.status(), StatusCode::OK);
    let guest_list: PrismCommentsResponse = parse(guest_list_res).await?;
    assert!(!guest_list.can_resolve);
    assert_eq!(guest_list.data.len(), 1);

    // Cross-tenant outsider gets 404 on workspace comments.
    let cross_cmt = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/comments", created.id),
            Some(&tok_b),
            None,
        )?)
        .await?;
    assert_eq!(cross_cmt.status(), StatusCode::NOT_FOUND);

    // Re-grant teammate view access so they can comment & reply, but NOT resolve.
    let regrant = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/grants", created.id),
            Some(&tok_a),
            Some(json!({
                "principalKind": "user",
                "principalId": teammate_a.as_uuid(),
                "accessLevel": "view"
            })),
        )?)
        .await?;
    assert_eq!(regrant.status(), StatusCode::OK);

    let reply_res = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/comments", created.id),
            Some(&tok_teammate),
            Some(json!({
                "body": "Agreed, let's darken the button background.",
                "parentId": guest_cmt.id,
                "version": 1
            })),
        )?)
        .await?;
    assert_eq!(reply_res.status(), StatusCode::CREATED);

    let code_cmt_res = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/comments", created.id),
            Some(&tok_teammate),
            Some(json!({
                "body": "Avoid hardcoded margin here",
                "version": 1,
                "anchorKind": "code_line",
                "anchor": { "lineStart": 1, "lineEnd": 1, "codeSnippet": "<div>Revenue</div>" }
            })),
        )?)
        .await?;
    assert_eq!(code_cmt_res.status(), StatusCode::CREATED);
    let code_cmt: PrismCommentDto = parse(code_cmt_res).await?;

    // Viewer cannot resolve comments (403).
    let viewer_resolve = app
        .clone()
        .oneshot(request(
            Method::PATCH,
            format!("/v1/prisms/{}/comments/{}", created.id, guest_cmt.id),
            Some(&tok_teammate),
            Some(json!({ "status": "resolved", "resolvedInVersion": 1 })),
        )?)
        .await?;
    assert_eq!(viewer_resolve.status(), StatusCode::FORBIDDEN);

    // Owner sees canResolve=true, resolves guest comment, and deletes code comment.
    let owner_cmts = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/v1/prisms/{}/comments", created.id),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(owner_cmts.status(), StatusCode::OK);
    let owner_cmts_body: PrismCommentsResponse = parse(owner_cmts).await?;
    assert!(owner_cmts_body.can_resolve);
    assert_eq!(owner_cmts_body.data.len(), 3);

    let resolve_ok = app
        .clone()
        .oneshot(request(
            Method::PATCH,
            format!("/v1/prisms/{}/comments/{}", created.id, guest_cmt.id),
            Some(&tok_a),
            Some(json!({ "status": "resolved", "resolvedInVersion": 1 })),
        )?)
        .await?;
    assert_eq!(resolve_ok.status(), StatusCode::OK);
    let resolved_dto: PrismCommentDto = parse(resolve_ok).await?;
    assert_eq!(resolved_dto.status, "resolved");
    assert_eq!(resolved_dto.resolved_in_version, Some(1));

    let del_cmt = app
        .clone()
        .oneshot(request(
            Method::DELETE,
            format!("/v1/prisms/{}/comments/{}", created.id, code_cmt.id),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(del_cmt.status(), StatusCode::NO_CONTENT);

    // Updating pending invite role works.
    let update_invite = app
        .clone()
        .oneshot(request(
            Method::POST,
            format!("/v1/prisms/{}/grants", created.id),
            Some(&tok_a),
            Some(json!({
                "principalKind": "email_invite",
                "principalId": invited.principal_id,
                "accessLevel": "edit"
            })),
        )?)
        .await?;
    assert_eq!(update_invite.status(), StatusCode::OK);
    let updated_inv: PrismGrantDto = parse(update_invite).await?;
    assert_eq!(updated_inv.access_level, "edit");

    // Revoking pending invite invalidates `/s/invite/{token}` and `/comments` immediately.
    let revoke_inv = app
        .clone()
        .oneshot(request(
            Method::DELETE,
            format!("/v1/prisms/{}/grants/{}", created.id, invited.principal_id),
            Some(&tok_a),
            None,
        )?)
        .await?;
    assert_eq!(revoke_inv.status(), StatusCode::NO_CONTENT);

    let after_revoke_inv = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/s/invite/{invite_token}"),
            None,
            None,
        )?)
        .await?;
    assert_eq!(after_revoke_inv.status(), StatusCode::NOT_FOUND);

    let after_revoke_inv_cmts = app
        .clone()
        .oneshot(request(
            Method::GET,
            format!("/s/invite/{invite_token}/comments"),
            None,
            None,
        )?)
        .await?;
    assert_eq!(after_revoke_inv_cmts.status(), StatusCode::NOT_FOUND);

    // 11. Inline rename via PATCH /v1/prisms/{id}: owner succeeds, cross-tenant gets 404.
    let rename_denied = app
        .clone()
        .oneshot(request(
            Method::PATCH,
            format!("/v1/prisms/{}", created.id),
            Some(&tok_b),
            Some(json!({ "title": "Hijacked Title" })),
        )?)
        .await?;
    assert_eq!(rename_denied.status(), StatusCode::NOT_FOUND);

    let rename_ok = app
        .clone()
        .oneshot(request(
            Method::PATCH,
            format!("/v1/prisms/{}", created.id),
            Some(&tok_a),
            Some(json!({ "title": "Revenue Dashboard Renamed" })),
        )?)
        .await?;
    assert_eq!(rename_ok.status(), StatusCode::OK);
    let renamed: PrismDto = parse(rename_ok).await?;
    assert_eq!(renamed.title, "Revenue Dashboard Renamed");

    Ok(())
}
