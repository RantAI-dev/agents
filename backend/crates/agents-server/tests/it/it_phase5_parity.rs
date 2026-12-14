//! Live PostgreSQL 18 contract tests for Phase 5 product parity: KB document reader,
//! MCP per-action approval policy, sandboxed public Prism sharing, design systems, agent
//! drafting, agent grants, and admin invite / access-check / SSO routes.
use crate::common::*;

use std::error::Error;

use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct Fixture {
    app: Router,
    tenant: TenantId,
    admin: UserId,
    member: UserId,
    peer_id: Uuid,
    admin_token: String,
    member_token: String,
    peer_token: String,
    outsider_token: String,
}

impl Fixture {
    async fn new() -> TestResult<Option<Self>> {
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
        let pool = DbPool::connect(&app_url, 4).await?;
        let tenant = TenantId::new();
        let other = TenantId::new();
        let admin = UserId::new();
        let member = UserId::new();
        let peer = UserId::new();
        let outsider = UserId::new();

        for id in [tenant, other] {
            sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Phase 5')")
                .bind(id.as_uuid())
                .bind(format!("phase5-{id}"))
                .execute(migrator.raw_pool())
                .await?;
        }
        for user in [admin, member, peer, outsider] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Phase 5')")
                .bind(user.as_uuid())
                .bind(format!("phase5-{user}@example.test"))
                .execute(migrator.raw_pool())
                .await?;
        }
        for (tenant_id, users) in [
            (
                tenant,
                vec![(admin, "admin"), (peer, "admin"), (member, "viewer")],
            ),
            (other, vec![(outsider, "admin")]),
        ] {
            let mut tx = pool.begin_tenant(tenant_id, None).await?;
            let wide = RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
            let narrow =
                RbacStore::create_role(&mut tx, "viewer", "Viewer", &["tenant.view".to_owned()])
                    .await?;
            for (user, slug) in users {
                sqlx::query("INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) VALUES ($1, $2, $3, $4)")
                    .bind(Uuid::now_v7()).bind(tenant_id.as_uuid()).bind(user.as_uuid()).bind(slug)
                    .execute(tx.conn()).await?;
                let (role, level) = if slug == "admin" {
                    (wide, AccessLevel::Admin)
                } else {
                    (narrow, AccessLevel::View)
                };
                RbacStore::assign_role(&mut tx, user, role, None).await?;
                RbacStore::upsert_resource_grant(
                    &mut tx,
                    "tenant",
                    tenant_id.as_uuid(),
                    PrincipalKind::User,
                    user.as_uuid(),
                    level,
                )
                .await?;
            }
            tx.commit().await?;
        }

        let (admin_token, member_token, peer_token, outsider_token) = (
            token(&pool, tenant, admin).await?,
            token(&pool, tenant, member).await?,
            token(&pool, tenant, peer).await?,
            token(&pool, other, outsider).await?,
        );
        let (app, openapi) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            ..AppState::default()
        });
        for path in [
            "/v1/kb/{id}/documents/{docId}",
            "/v1/design-systems",
            "/v1/agents/draft",
            "/v1/agents/{id}/grants",
            "/v1/admin/sso",
        ] {
            assert!(
                openapi.paths.paths.contains_key(path),
                "missing OpenAPI path: {path}"
            );
        }
        Ok(Some(Self {
            app,
            tenant,
            admin,
            member,
            peer_id: peer.as_uuid(),
            admin_token,
            member_token,
            peer_token,
            outsider_token,
        }))
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
    ) -> TestResult<Response> {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(auth) = auth {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {auth}"));
        }
        let bytes = body
            .map(|value| serde_json::to_vec(&value))
            .transpose()?
            .unwrap_or_default();
        Ok(self
            .app
            .clone()
            .oneshot(builder.body(Body::from(bytes))?)
            .await?)
    }

    async fn expect(
        &self,
        method: Method,
        path: &str,
        auth: Option<&str>,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<Value> {
        let res = self.call(method.clone(), path, auth, body).await?;
        let actual = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        assert_eq!(actual, status, "{method} {path}: {text}");
        if text.is_empty() {
            Ok(Value::Null)
        } else {
            Ok(serde_json::from_str(&text)?)
        }
    }
}

fn at<'a>(value: &'a Value, path: &str) -> TestResult<&'a Value> {
    value
        .pointer(path)
        .ok_or_else(|| format!("missing {path} in {value}").into())
}

#[tokio::test]
async fn kb_document_detail_splits_pages_and_isolates_tenants() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kb = f
        .expect(
            Method::POST,
            "/v1/kb",
            Some(&f.admin_token),
            Some(json!({"name": "Policy KB"})),
            StatusCode::CREATED,
        )
        .await?;
    let kb_id = id(&kb)?;
    let content = "First paragraph about travel.\n\nSecond paragraph about receipts.\n\n\
                   Third paragraph about limits.\n\nFourth paragraph about appeals.";
    let doc = f
        .expect(
            Method::POST,
            &format!("/v1/kb/{kb_id}/documents"),
            Some(&f.admin_token),
            Some(json!({
                "title": "Travel policy", "sourceType": "markdown", "filename": "travel.md",
                "contentText": content, "pageCount": 2
            })),
            StatusCode::CREATED,
        )
        .await?;
    let path = format!("/v1/kb/{kb_id}/documents/{}", id(&doc)?);
    let detail = f
        .expect(
            Method::GET,
            &path,
            Some(&f.admin_token),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&detail, "/pageCount")?, &json!(2));
    assert_eq!(at(&detail, "/contentText")?, &json!(content));
    let pages = at(&detail, "/pages")?.as_array().ok_or("missing pages")?;
    assert_eq!(pages.len(), 2);
    let joined = pages
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(joined.contains("First paragraph") && joined.contains("Fourth paragraph"));
    f.expect(
        Method::GET,
        &path,
        Some(&f.outsider_token),
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    f.expect(
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{}", Uuid::now_v7()),
        Some(&f.admin_token),
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn mcp_approval_policy_round_trips_and_rejects_invalid_values() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let create = json!({
        "name": "Tools", "endpointUrl": "https://tools.example.test/mcp",
        "credentialMode": "personal",
        "tools": [
            {"toolName": "auto", "approvalPolicy": "automatic"},
            {"toolName": "ask"}
        ]
    });
    let server = f
        .expect(
            Method::POST,
            "/v1/mcp/servers",
            Some(&f.admin_token),
            Some(create),
            StatusCode::CREATED,
        )
        .await?;
    let tools = at(&server, "/tools")?.as_array().ok_or("missing tools")?;
    let find_tool = |name: &str| -> TestResult<&Value> {
        tools
            .iter()
            .find(|tool| tool.get("toolName") == Some(&json!(name)))
            .ok_or_else(|| format!("missing tool {name}").into())
    };
    let auto: &Value = find_tool("auto")?;
    let ask: &Value = find_tool("ask")?;
    assert_eq!(auto.get("approvalPolicy"), Some(&json!("automatic")));
    assert_eq!(ask.get("approvalPolicy"), Some(&json!("ask")));
    let invalid = json!({
        "name": "Bad", "endpointUrl": "https://tools.example.test/mcp",
        "credentialMode": "personal",
        "tools": [{"toolName": "bad", "approvalPolicy": "whenever"}]
    });
    f.expect(
        Method::POST,
        "/v1/mcp/servers",
        Some(&f.admin_token),
        Some(invalid.clone()),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let server_path = format!("/v1/mcp/servers/{}", id(&server)?);
    let tool_id = id(auto)?;
    f.expect(
        Method::PATCH,
        &server_path,
        Some(&f.admin_token),
        Some(json!({"toolUpdates": [{"toolId": Uuid::now_v7(), "approvalPolicy": "whenever"}]})),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let patched = f
        .expect(
            Method::PATCH,
            &server_path,
            Some(&f.admin_token),
            Some(json!({"toolUpdates": [{"toolId": tool_id, "approvalPolicy": "disabled"}]})),
            StatusCode::OK,
        )
        .await?;
    let patched_tools = at(&patched, "/tools")?.as_array().ok_or("missing tools")?;
    let patched_auto = patched_tools
        .iter()
        .find(|tool| tool.get("toolName") == Some(&json!("auto")))
        .ok_or("missing auto")?;
    assert_eq!(patched_auto.get("approvalPolicy"), Some(&json!("disabled")));
    assert_eq!(patched_auto.get("isDelegatedEnabled"), Some(&json!(false)));
    Ok(())
}

#[tokio::test]
async fn public_prism_share_renders_sandboxed_html_and_rejects_unknown_tokens() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let body = "<main><h1>Shared</h1><script>alert('x')</script></main>";
    let prism = f
        .expect(
            Method::POST,
            "/v1/prisms",
            Some(&f.admin_token),
            Some(json!({
                "kind": "html", "title": "Public <b>Prism</b>", "bodyContent": body,
                "entryFile": "index.html",
                "files": [{"path": "index.html", "contentType": "text/html",
                           "sizeBytes": body.len(), "sha256Hex": agents_mcp::sha256_hex(body)}]
            })),
            StatusCode::OK,
        )
        .await?;
    let link = f
        .expect(
            Method::POST,
            &format!("/v1/prisms/{}/public-links", id(&prism)?),
            Some(&f.admin_token),
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    let token = at(&link, "/token")?.as_str().ok_or("missing share token")?;
    let res = f
        .call(Method::GET, &format!("/s/{token}"), None, None)
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let csp = res
        .headers()
        .get("content-security-policy")
        .and_then(|value| value.to_str().ok())
        .ok_or("missing CSP header")?;
    // Track 2: Public share uses strict zero-egress CSP (no https: image exfiltration,
    // connect-src 'none', frame-ancestors 'none') + `sandbox="allow-scripts"` (no allow-same-origin)
    // so compiled offline React/Mermaid/Deck/HTML prisms work live while remaining isolated.
    assert_eq!(
        csp,
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; connect-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'; frame-ancestors 'none'"
    );
    assert_eq!(
        res.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("text/html; charset=utf-8")
    );
    let html = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(html.contains("Public &lt;b&gt;Prism&lt;/b&gt;"), "{html}");
    assert!(
        html.contains("sandbox=\"allow-scripts\"")
            && !html.contains("allow-same-origin")
            && html.contains("srcdoc="),
        "{html}"
    );
    assert!(html.contains("&lt;script&gt;"), "{html}");
    assert!(!html.contains("<script>alert"), "{html}");
    let missing = f
        .call(Method::GET, &format!("/s/{}", "a".repeat(43)), None, None)
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn design_systems_crud_respects_tenant_isolation() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let created = f
        .expect(
            Method::POST,
            "/v1/design-systems",
            Some(&f.admin_token),
            Some(json!({
                "name": "Brand", "tokensJson": {"color": {"primary": "#123456"}},
                "designRulesMd": "Use the primary color."
            })),
            StatusCode::CREATED,
        )
        .await?;
    let path = format!("/v1/design-systems/{}", id(&created)?);
    let listed = f
        .expect(
            Method::GET,
            "/v1/design-systems",
            Some(&f.admin_token),
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(
        at(&listed, "/data")?
            .as_array()
            .is_some_and(|data| data.iter().any(|v| v.get("id") == created.get("id")))
    );
    let foreign = f
        .expect(
            Method::GET,
            "/v1/design-systems",
            Some(&f.outsider_token),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&foreign, "/data")?.as_array().map(Vec::len), Some(0));
    f.expect(
        Method::DELETE,
        &path,
        Some(&f.outsider_token),
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    // A Prism that used it must not keep it from being deleted, and stays readable after.
    let body = "<h1>On brand</h1>";
    let prism = f
        .expect(
            Method::POST,
            "/v1/prisms",
            Some(&f.admin_token),
            Some(json!({
                "kind": "html", "title": "On brand", "bodyContent": body,
                "entryFile": "index.html", "designSystemId": id(&created)?,
                "files": [{"path": "index.html", "contentType": "text/html",
                           "sizeBytes": body.len(), "sha256Hex": agents_mcp::sha256_hex(body)}]
            })),
            StatusCode::OK,
        )
        .await?;
    f.expect(
        Method::DELETE,
        &path,
        Some(&f.admin_token),
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.expect(
        Method::DELETE,
        &path,
        Some(&f.admin_token),
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let kept = f
        .expect(
            Method::GET,
            &format!("/v1/prisms/{}", id(&prism)?),
            Some(&f.admin_token),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&kept, "/versions/0/resolvedTheme/--ds-accent")?,
        "#123456"
    );
    Ok(())
}

#[tokio::test]
async fn agent_draft_returns_a_valid_structured_draft() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let prompt = "A concise policy assistant that always cites its sources";
    let draft = f
        .expect(
            Method::POST,
            "/v1/agents/draft",
            Some(&f.admin_token),
            Some(json!({"prompt": prompt})),
            StatusCode::OK,
        )
        .await?;
    assert!(
        at(&draft, "/draft/name")?
            .as_str()
            .is_some_and(|name| !name.is_empty())
    );
    assert!(
        at(&draft, "/draft/systemPrompt")?
            .as_str()
            .is_some_and(|text| text.contains(prompt))
    );
    assert_eq!(at(&draft, "/draft/answerLength")?, &json!("balanced"));
    assert_eq!(at(&draft, "/usedLlm")?, &json!(false));
    assert!(
        at(&draft, "/summary")?
            .as_str()
            .is_some_and(|summary| !summary.is_empty())
    );
    let revised = f
        .expect(
            Method::POST,
            "/v1/agents/draft",
            Some(&f.admin_token),
            Some(json!({"prompt": "Make it terse", "currentDraft": at(&draft, "/draft")?.clone()})),
            StatusCode::OK,
        )
        .await?;
    assert!(
        at(&revised, "/draft/openingQuestions")?
            .as_array()
            .is_some_and(|q| !q.is_empty())
    );
    f.expect(
        Method::POST,
        "/v1/agents/draft",
        Some(&f.admin_token),
        Some(json!({"prompt": "   "})),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn agent_grants_change_peer_visibility_and_revoke_cleanly() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let agent = f
        .expect(
            Method::POST,
            "/v1/agents",
            Some(&f.admin_token),
            Some(json!({"name": "Shared Agent"})),
            StatusCode::OK,
        )
        .await?;
    let path = format!("/v1/agents/{}", id(&agent)?);
    let grants_path = format!("{path}/grants");
    f.expect(
        Method::GET,
        &path,
        Some(&f.peer_token),
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    let grant = f
        .expect(
            Method::POST,
            &grants_path,
            Some(&f.admin_token),
            Some(json!({
                "principalKind": "user", "principalId": f.peer_id, "accessLevel": "view"
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&grant, "/principalKind")?, &json!("user"));
    assert_eq!(at(&grant, "/accessLevel")?, &json!("view"));
    let listed = f
        .expect(
            Method::GET,
            &grants_path,
            Some(&f.admin_token),
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(at(&listed, "/data")?.as_array().is_some_and(|data| {
        data.iter()
            .any(|v| v.get("principalId") == grant.get("principalId"))
    }));
    f.expect(
        Method::GET,
        &path,
        Some(&f.peer_token),
        None,
        StatusCode::OK,
    )
    .await?;
    f.expect(
        Method::POST,
        &grants_path,
        Some(&f.member_token),
        Some(json!({
            "principalKind": "user", "principalId": f.peer_id, "accessLevel": "view"
        })),
        StatusCode::NOT_FOUND,
    )
    .await?;
    f.expect(
        Method::DELETE,
        &format!("{grants_path}/{}", f.peer_id),
        Some(&f.admin_token),
        None,
        StatusCode::NO_CONTENT,
    )
    .await?;
    f.expect(
        Method::GET,
        &path,
        Some(&f.peer_token),
        None,
        StatusCode::NOT_FOUND,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn admin_invite_access_check_and_sso_require_admin() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let invited = f
        .expect(
            Method::POST,
            "/v1/admin/users/invite",
            Some(&f.admin_token),
            Some(json!({
                "email": "new.user@example.test", "displayName": "New User",
                "roleSlug": "member"
            })),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(at(&invited, "/status")?, &json!("active"));
    let allow = f
        .expect(
            Method::POST,
            "/v1/admin/access-check",
            Some(&f.admin_token),
            Some(json!({
                "userId": f.admin, "featureKey": "admin", "permission": "users.read",
                "resourceKind": "tenant", "resourceId": f.tenant, "requiredLevel": "admin"
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&allow, "/decision")?, &json!("allow"));
    assert_eq!(at(&allow, "/allowed")?, &json!(true));
    let deny = f
        .expect(
            Method::POST,
            "/v1/admin/access-check",
            Some(&f.admin_token),
            Some(json!({
                "userId": f.member, "featureKey": "admin", "permission": "admin.users.write",
                "resourceKind": "tenant", "resourceId": f.tenant, "requiredLevel": "admin"
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&deny, "/decision")?, &json!("deny_forbidden"));
    assert_eq!(at(&deny, "/allowed")?, &json!(false));
    let sso = f
        .expect(
            Method::POST,
            "/v1/admin/sso",
            Some(&f.admin_token),
            Some(json!({
                "kind": "oidc", "displayName": "Corp IdP",
                "issuerUrl": "https://idp.example.test", "clientId": "client-1",
                "pendingDomain": "example.test"
            })),
            StatusCode::CREATED,
        )
        .await?;
    assert!(
        at(&sso, "/dnsTxtToken")?
            .as_str()
            .is_some_and(|token| token.starts_with("rantai-verify="))
    );
    assert!(sso.get("clientSecretEnvelope").is_none());
    let page = f
        .expect(
            Method::GET,
            "/v1/admin/sso",
            Some(&f.admin_token),
            None,
            StatusCode::OK,
        )
        .await?;
    assert!(
        at(&page, "/data")?
            .as_array()
            .is_some_and(|data| data.iter().any(|v| v.get("id") == sso.get("id")))
    );
    f.expect(
        Method::POST,
        "/v1/admin/users/invite",
        Some(&f.member_token),
        Some(json!({"email": "blocked@example.test", "displayName": "Blocked"})),
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::GET,
        "/v1/admin/sso",
        Some(&f.member_token),
        None,
        StatusCode::FORBIDDEN,
    )
    .await?;
    f.expect(
        Method::POST,
        "/v1/admin/access-check",
        Some(&f.member_token),
        Some(json!({
            "userId": f.admin, "featureKey": "admin", "permission": "users.read",
            "resourceKind": "tenant", "resourceId": f.tenant, "requiredLevel": "admin"
        })),
        StatusCode::FORBIDDEN,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn default_agents_are_editable_non_deletable_and_ground_knowledge_chat() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let page = f
        .expect(
            Method::GET,
            "/v1/agents",
            Some(&f.peer_token),
            None,
            StatusCode::OK,
        )
        .await?;
    let items = at(&page, "/data")?.as_array().ok_or("missing data")?;
    let [just_row, knowledge_row, ..] = items.as_slice() else {
        return Err("missing default agents".into());
    };
    assert_eq!(
        just_row.get("intendedPurpose"),
        Some(&json!("default:just-chat"))
    );
    assert_eq!(just_row.get("name"), Some(&json!("Just Chat")));
    assert_eq!(just_row.get("ownedByMe"), Some(&json!(false)));
    assert_eq!(
        knowledge_row.get("intendedPurpose"),
        Some(&json!("default:knowledge-chat"))
    );
    assert_eq!(knowledge_row.get("name"), Some(&json!("Knowledge Chat")));
    assert_eq!(knowledge_row.get("ownedByMe"), Some(&json!(false)));

    let just_id = id(just_row)?;
    let knowledge_id = id(knowledge_row)?;

    let patched = f
        .expect(
            Method::PATCH,
            &format!("/v1/agents/{just_id}"),
            Some(&f.peer_token),
            Some(json!({
                "description": "Customized workspace chat assistant",
                "systemPrompt": "Always reply concisely in bullet points.",
                "intendedPurpose": "should-not-overwrite-marker"
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&patched, "/description")?,
        &json!("Customized workspace chat assistant")
    );
    assert_eq!(
        at(&patched, "/systemPrompt")?,
        &json!("Always reply concisely in bullet points.")
    );
    assert_eq!(
        at(&patched, "/intendedPurpose")?,
        &json!("default:just-chat")
    );

    f.expect(
        Method::DELETE,
        &format!("/v1/agents/{just_id}"),
        Some(&f.admin_token),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await?;
    f.expect(
        Method::DELETE,
        &format!("/v1/agents/{knowledge_id}"),
        Some(&f.admin_token),
        None,
        StatusCode::BAD_REQUEST,
    )
    .await?;

    let kb = f
        .expect(
            Method::POST,
            "/v1/kb",
            Some(&f.admin_token),
            Some(json!({"name": "Default Knowledge KB", "description": "Company handbook"})),
            StatusCode::CREATED,
        )
        .await?;
    let kb_id = id(&kb)?;
    f.expect(
        Method::POST,
        &format!("/v1/kb/{kb_id}/documents"),
        Some(&f.admin_token),
        Some(json!({
            "title": "Onboarding Handbook",
            "sourceType": "markdown",
            "filename": "handbook.md",
            "contentText": "Every new engineer receives a stipend of 4200 credits on day one."
        })),
        StatusCode::CREATED,
    )
    .await?;
    let chat = f
        .expect(
            Method::POST,
            "/v1/chats",
            Some(&f.admin_token),
            Some(json!({"title": "Default KC test", "agentId": knowledge_id})),
            StatusCode::CREATED,
        )
        .await?;
    let chat_id = id(&chat)?;
    let res = f
        .call(
            Method::POST,
            &format!("/v1/chats/{chat_id}/messages"),
            Some(&f.admin_token),
            Some(json!({"content": "What stipend does a new engineer receive?"})),
        )
        .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let sse = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        sse.contains("event: citations") && sse.contains("Onboarding Handbook"),
        "expected default Knowledge Chat agent to ground and cite tenant KB, got: {sse}"
    );

    let just_chat = f
        .expect(
            Method::POST,
            "/v1/chats",
            Some(&f.admin_token),
            Some(json!({"title": "Default JC test", "agentId": just_id})),
            StatusCode::CREATED,
        )
        .await?;
    let just_chat_id = id(&just_chat)?;
    let just_res = f
        .call(
            Method::POST,
            &format!("/v1/chats/{just_chat_id}/messages"),
            Some(&f.admin_token),
            Some(json!({"content": "stipend"})),
        )
        .await?;
    assert_eq!(just_res.status(), StatusCode::OK);
    let just_sse = String::from_utf8(just_res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        !just_sse.contains("event: citations"),
        "expected default Just Chat agent with no KBs not to retrieve KB citations, got: {just_sse}"
    );
    Ok(())
}
