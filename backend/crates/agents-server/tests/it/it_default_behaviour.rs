//! Default behaviour, end to end (`docs/design/default-behaviour.md`, Tests and proof).
//!
//! A stub LLM records every request, so the reach assertions are on the wire: the canvas
//! override reaches chat, agent test and evals, never the router's decision call. The PATCH
//! tests pin the tri-state `defaults` semantics and server-stamped `basedOn`; the route
//! tests pin the prompts/preview authorization (read check, `canEdit`, `load_agent` View
//! grant, cookie Origin CSRF).
use crate::common::*;

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_auth::csrf::COOKIE_NAME;
use agents_auth::sessions::SessionService;
use agents_core::ai_policy::AiPolicy;
use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

const MARKER_A: &str = "CANVAS-A-MARKER-7f3 brand teal";
const MARKER_B: &str = "CANVAS-B-MARKER-9c1 brand rust";

fn sse_text(text: &str) -> String {
    let chunk = json!({"choices": [{"delta": {"content": text}}]});
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

struct Stub {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    decisions: Arc<Mutex<VecDeque<String>>>,
}

impl Stub {
    async fn spawn() -> TestResult<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let decisions: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let (sink, dec) = (Arc::clone(&requests), Arc::clone(&decisions));
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let Some(body) = read_http_body(&mut stream).await else {
                    continue;
                };
                if let Ok(mut bodies) = sink.lock() {
                    bodies.push(body.clone());
                }
                let frame = if body.contains("\"response_format\"") {
                    let payload = dec
                        .lock()
                        .ok()
                        .and_then(|mut q| q.pop_front())
                        .unwrap_or_else(default_decision);
                    sse_text(&payload)
                } else {
                    sse_text("stub answer")
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    frame.len(),
                    frame
                );
                if stream.write_all(response.as_bytes()).await.is_ok() {
                    let _ = stream.flush().await;
                }
            }
        });
        Ok(Self {
            base_url: format!("http://{addr}"),
            requests,
            decisions,
        })
    }

    fn enqueue_decision(&self) -> TestResult<()> {
        let mut q = self.decisions.lock().map_err(|_| "decision queue lock")?;
        q.push_back(default_decision());
        Ok(())
    }

    fn all_requests(&self) -> TestResult<Vec<String>> {
        Ok(self.requests.lock().map_err(|_| "requests lock")?.clone())
    }

    fn decision_requests(&self) -> TestResult<Vec<String>> {
        Ok(self
            .all_requests()?
            .into_iter()
            .filter(|b| b.contains("\"response_format\""))
            .collect())
    }

    fn chat_requests(&self) -> TestResult<Vec<String>> {
        Ok(self
            .all_requests()?
            .into_iter()
            .filter(|b| !b.contains("\"response_format\""))
            .collect())
    }

    fn chat_since(&self, offset: usize) -> TestResult<Vec<String>> {
        let all = self.chat_requests()?;
        Ok(all.into_iter().skip(offset).collect())
    }

    fn chat_count(&self) -> TestResult<usize> {
        Ok(self.chat_requests()?.len())
    }
}

fn default_decision() -> String {
    json!({
        "standaloneQuery": "standalone",
        "route": {"candidates": [], "switch": false},
        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
    })
    .to_string()
}

struct Fixture {
    pool: DbPool,
    tenant_a: TenantId,
    owner_a_user: UserId,
    mcp_a_user: UserId,
    owner_a: String,
    mcp_a: String,
    member_a: String,
    owner_b: String,
    stub: Stub,
    app: Router,
    state: AppState,
}

async fn make_user(
    pool: &DbPool,
    tenant: TenantId,
    label: &str,
    role_slug: &str,
    permissions: &[&str],
) -> TestResult<(UserId, String)> {
    let user = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(user.as_uuid())
        .bind(format!("{label}-{user}@example.test"))
        .bind(label)
        .execute(pool.raw_pool())
        .await?;
    let mut tx = pool.begin_tenant(tenant, Some(user)).await?;
    sqlx::query(
        "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
         VALUES ($1, $2, $3, $4, 'active')",
    )
    .bind(Uuid::now_v7())
    .bind(tenant.as_uuid())
    .bind(user.as_uuid())
    .bind(role_slug)
    .execute(tx.conn())
    .await?;
    if !permissions.is_empty() {
        let granted: Vec<String> = permissions.iter().map(|p| (*p).to_owned()).collect();
        let role =
            RbacStore::create_role(&mut tx, label, "Default behaviour test", &granted).await?;
        RbacStore::assign_role(&mut tx, user, role, None).await?;
    }
    tx.commit().await?;
    let token = token(pool, tenant, user).await?;
    Ok((user, token))
}

async fn fixture() -> TestResult<Option<Fixture>> {
    let Some((migrator_url, app_url)) = pg_urls() else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(None);
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 6).await?;
    let tenant_a = TenantId::new();
    let tenant_b = TenantId::new();
    for tenant in [tenant_a, tenant_b] {
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Default Behaviour')")
            .bind(tenant.as_uuid())
            .bind(format!("default-behaviour-{tenant}"))
            .execute(migrator.raw_pool())
            .await?;
    }
    let (owner_a_user, owner_a) = make_user(&pool, tenant_a, "db-owner-a", "admin", &["*"]).await?;
    // `agent.view` is the baseline every member role carries; `mcp.write` is what makes this
    // user a tenant admin for reading AI policy without the right to change it.
    let (mcp_a_user, mcp_a) = make_user(
        &pool,
        tenant_a,
        "db-mcp-a",
        "member",
        &["mcp.write", "agent.view"],
    )
    .await?;
    let (_, member_a) = make_user(&pool, tenant_a, "db-member-a", "member", &[]).await?;
    let (_, owner_b) = make_user(&pool, tenant_b, "db-owner-b", "admin", &["*"]).await?;
    let stub = Stub::spawn().await?;
    let state = AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(Arc::from(stub.base_url.as_str())),
        llm_default_model: Arc::from("stub-model"),
        ..AppState::default()
    };
    let (app, _) = build_router_and_openapi(state.clone());
    Ok(Some(Fixture {
        pool,
        tenant_a,
        owner_a_user,
        mcp_a_user,
        owner_a,
        mcp_a,
        member_a,
        owner_b,
        stub,
        app,
        state,
    }))
}

async fn get_policy(app: &Router, token: &str) -> TestResult<Value> {
    json_expect(
        app,
        Method::GET,
        "/v1/admin/ai-policy",
        token,
        None,
        StatusCode::OK,
    )
    .await
}

fn policy_version(dto: &Value) -> TestResult<i64> {
    dto.get("version")
        .and_then(Value::as_i64)
        .ok_or_else(|| "missing policy version".into())
}

async fn patch_policy_raw(
    app: &Router,
    token: &str,
    policy: &Value,
    expected_version: i64,
) -> TestResult<(StatusCode, Value)> {
    let res = call(
        app,
        Method::PATCH,
        "/v1/admin/ai-policy",
        token,
        Some(json!({"policy": policy, "expectedVersion": expected_version})),
    )
    .await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    let value: Value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text)?
    };
    Ok((status, value))
}

fn base_policy() -> TestResult<Value> {
    Ok(serde_json::to_value(AiPolicy::default())?)
}

fn with_defaults(mut policy: Value, defaults: Value) -> TestResult<Value> {
    if let Some(obj) = policy.as_object_mut() {
        obj.insert("defaults".to_owned(), defaults);
    }
    Ok(policy)
}

fn override_patch(text: &str, based_on: Option<&str>, acknowledge: bool) -> Value {
    let mut patch = json!({"text": text, "acknowledgeUpdate": acknowledge});
    if let Some(based_on) = based_on
        && let Some(obj) = patch.as_object_mut()
    {
        obj.insert("basedOn".to_owned(), json!(based_on));
    }
    json!({"artDirection": patch})
}

/// `(text, basedOn)` of the stored override in a policy DTO, or `None` when reset/absent.
fn stored_override(dto: &Value) -> Option<(String, String)> {
    let text = dto.pointer("/policy/defaults/artDirection/text")?;
    let based_on = dto.pointer("/policy/defaults/artDirection/basedOn")?;
    Some((text.as_str()?.to_owned(), based_on.as_str()?.to_owned()))
}

async fn set_override(f: &Fixture, text: &str, expected_version: i64) -> TestResult<Value> {
    let policy = with_defaults(base_policy()?, override_patch(text, None, false))?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &policy, expected_version).await?;
    assert_eq!(status, StatusCode::OK, "set override: {body}");
    Ok(body)
}

async fn corrupt_based_on(f: &Fixture, based_on: &str) -> TestResult<()> {
    let mut tx = f
        .pool
        .begin_tenant(f.tenant_a, Some(f.owner_a_user))
        .await?;
    sqlx::query(
        "UPDATE tenant_ai_policies \
         SET policy = jsonb_set(policy, '{defaults,artDirection,basedOn}', to_jsonb($2::text)) \
         WHERE tenant_id = $1",
    )
    .bind(f.tenant_a.as_uuid())
    .bind(based_on)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn get_prompts(app: &Router, token: &str) -> TestResult<Value> {
    json_expect(
        app,
        Method::GET,
        "/v1/admin/ai-policy/prompts",
        token,
        None,
        StatusCode::OK,
    )
    .await
}

async fn create_chat(app: &Router, token: &str, body: Value) -> TestResult<Uuid> {
    let chat = json_expect(
        app,
        Method::POST,
        "/v1/chats",
        token,
        Some(body),
        StatusCode::CREATED,
    )
    .await?;
    Ok(serde_json::from_value(
        chat.get("id").cloned().ok_or("missing chat id")?,
    )?)
}

async fn post_message(app: &Router, token: &str, chat: Uuid, body: Value) -> TestResult<String> {
    let res = call(
        app,
        Method::POST,
        &format!("/v1/chats/{chat}/messages"),
        token,
        Some(body),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    Ok(String::from_utf8(
        res.into_body().collect().await?.to_bytes().to_vec(),
    )?)
}

async fn preview(
    f: &Fixture,
    token: &str,
    agent_id: Uuid,
    canvases: bool,
) -> TestResult<(StatusCode, Value)> {
    let res = call(
        &f.app,
        Method::POST,
        "/v1/admin/ai-policy/prompt-preview",
        token,
        Some(json!({"agentId": agent_id, "canvases": canvases})),
    )
    .await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    let value: Value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text)?
    };
    Ok((status, value))
}

#[tokio::test]
async fn patch_tri_state_and_based_on_semantics() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };

    // Set: text normalises, and a client-sent basedOn is ignored (server stamps @2).
    let policy = with_defaults(
        base_policy()?,
        override_patch(
            &format!("  \r\n{MARKER_A}\r\n"),
            Some("art_direction@999"),
            false,
        ),
    )?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &policy, 0).await?;
    assert_eq!(status, StatusCode::OK, "initial set: {body}");
    assert_eq!(
        stored_override(&body),
        Some((MARKER_A.to_owned(), "art_direction@3".to_owned()))
    );
    let mut version = policy_version(&body)?;

    // Absent `defaults` keeps the stored override.
    let mut omitted = base_policy()?;
    if let Some(obj) = omitted.as_object_mut() {
        obj.remove("defaults");
    }
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &omitted, version).await?;
    assert_eq!(status, StatusCode::OK, "absent defaults: {body}");
    assert_eq!(
        stored_override(&body).map(|(text, _)| text),
        Some(MARKER_A.to_owned())
    );
    version = policy_version(&body)?;

    // `{}` keeps it too.
    let policy = with_defaults(base_policy()?, json!({}))?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &policy, version).await?;
    assert_eq!(status, StatusCode::OK, "empty-object defaults: {body}");
    assert_eq!(
        stored_override(&body).map(|(text, _)| text),
        Some(MARKER_A.to_owned())
    );
    version = policy_version(&body)?;

    // Round-trip: sending the whole loaded policy back (including basedOn) saves cleanly.
    let loaded = get_policy(&f.app, &f.owner_a).await?;
    let whole = loaded
        .get("policy")
        .cloned()
        .ok_or("missing loaded policy")?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &whole, version).await?;
    assert_eq!(status, StatusCode::OK, "whole-policy round-trip: {body}");
    assert_eq!(
        stored_override(&body),
        Some((MARKER_A.to_owned(), "art_direction@3".to_owned()))
    );
    version = policy_version(&body)?;

    // Simulate a registry bump: the stored basedOn is now stale. An unrelated save that
    // sends the same text must keep the stale stamp...
    corrupt_based_on(&f, "art_direction@1").await?;
    let loaded = get_policy(&f.app, &f.owner_a).await?;
    let whole = loaded
        .get("policy")
        .cloned()
        .ok_or("missing loaded policy")?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &whole, version).await?;
    assert_eq!(status, StatusCode::OK, "stale round-trip: {body}");
    assert_eq!(
        stored_override(&body),
        Some((MARKER_A.to_owned(), "art_direction@1".to_owned()))
    );
    version = policy_version(&body)?;

    // ...until acknowledgeUpdate confirms the current revision ("Keep my version").
    let policy = with_defaults(
        base_policy()?,
        override_patch(MARKER_A, Some("art_direction@1"), true),
    )?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &policy, version).await?;
    assert_eq!(status, StatusCode::OK, "acknowledgeUpdate: {body}");
    assert_eq!(
        stored_override(&body),
        Some((MARKER_A.to_owned(), "art_direction@3".to_owned()))
    );
    version = policy_version(&body)?;

    // Explicit null resets to the RantAI default.
    let policy = with_defaults(base_policy()?, json!({"artDirection": Value::Null}))?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &policy, version).await?;
    assert_eq!(status, StatusCode::OK, "null reset: {body}");
    assert_eq!(stored_override(&body), None);
    assert_eq!(
        body.pointer("/policy/defaults/artDirection"),
        Some(&Value::Null),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn patch_override_validation_pointers_and_codes() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let saved = set_override(&f, MARKER_A, 0).await?;
    let version = policy_version(&saved)?;

    for (text, code) in [
        ("   ".to_owned(), "required"),
        ("x".repeat(6001), "too_long"),
        ("bad\u{0}text".to_owned(), "invalid_format"),
    ] {
        let policy = with_defaults(base_policy()?, override_patch(&text, None, false))?;
        let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &policy, version).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{code}: {body}");
        let rendered = body.to_string();
        assert!(
            rendered.contains("/policy/defaults/artDirection/text"),
            "pointer missing for {code}: {body}"
        );
        assert!(rendered.contains(code), "code {code} missing: {body}");
    }

    // Exactly 6000 characters is accepted (positive control for the boundary above).
    let policy = with_defaults(
        base_policy()?,
        override_patch(&"x".repeat(6000), None, false),
    )?;
    let (status, body) = patch_policy_raw(&f.app, &f.owner_a, &policy, version).await?;
    assert_eq!(status, StatusCode::OK, "6000 chars: {body}");
    Ok(())
}

#[tokio::test]
async fn prompts_route_permissions_content_and_outdated() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };

    // A plain member cannot read prompts.
    let res = call(
        &f.app,
        Method::GET,
        "/v1/admin/ai-policy/prompts",
        &f.member_a,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    // The owner gets the full surface; a fresh tenant still sees both seeded personas
    // (ensure_default_agents runs before the persona query).
    let prompts = get_prompts(&f.app, &f.owner_a).await?;
    assert_eq!(prompts.get("canEdit"), Some(&json!(true)), "{prompts}");
    let defaults = prompts
        .get("defaults")
        .and_then(Value::as_array)
        .ok_or("missing defaults")?;
    assert_eq!(defaults.len(), 2, "{prompts}");
    let art = defaults.first().ok_or("missing art_direction row")?;
    assert_eq!(art.get("id"), Some(&json!("art_direction")), "{art}");
    assert_eq!(art.get("title"), Some(&json!("Canvas style")), "{art}");
    assert_eq!(
        art.get("revision"),
        Some(&json!("art_direction@3")),
        "{art}"
    );
    assert_eq!(art.get("overridable"), Some(&json!(true)), "{art}");
    assert_eq!(art.get("override"), Some(&Value::Null), "{art}");
    let art_text = art.get("text").and_then(Value::as_str).unwrap_or_default();
    assert!(
        art_text.contains("Visual craft for `react` and `html`"),
        "{art_text}"
    );
    let craft = defaults.get(1).ok_or("missing canvas_craft row")?;
    assert_eq!(craft.get("id"), Some(&json!("canvas_craft")), "{craft}");
    assert_eq!(
        craft.get("revision"),
        Some(&json!("canvas_craft@2")),
        "{craft}"
    );
    assert_eq!(craft.get("overridable"), Some(&json!(false)), "{craft}");
    let craft_text = craft
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        craft_text.contains("When the user names no format"),
        "{craft_text}"
    );
    assert!(craft_text.contains("NEVER invent ratings"), "{craft_text}");

    let personas = prompts
        .get("personas")
        .and_then(Value::as_array)
        .ok_or("missing personas")?;
    assert_eq!(
        personas.len(),
        2,
        "fresh tenant must get both personas: {prompts}"
    );
    let just = personas.first().ok_or("missing Just Chat persona")?;
    assert_eq!(just.get("name"), Some(&json!("Just Chat")), "{just}");
    assert_eq!(just.get("usesDefault"), Some(&json!(true)), "{just}");
    assert!(
        just.get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains("You are Just Chat"),
        "{just}"
    );

    let rules = prompts
        .get("platformRules")
        .and_then(Value::as_array)
        .ok_or("missing platformRules")?;
    let when_of = |id: &str| {
        rules
            .iter()
            .find(|rule| rule.get("id").and_then(Value::as_str) == Some(id))
            .and_then(|rule| rule.get("when").and_then(Value::as_str))
            .map(str::to_owned)
    };
    assert_eq!(when_of("platform_rules").as_deref(), Some("always"));
    assert_eq!(when_of("artifact_contract").as_deref(), Some("canvases_on"));
    assert_eq!(when_of("canvases_off").as_deref(), Some("canvases_off"));
    assert_eq!(when_of("kb_tools").as_deref(), Some("knowledge_tools"));
    assert_eq!(when_of("tool_loop").as_deref(), Some("tool_loop"));
    assert_eq!(when_of("tool_budget").as_deref(), Some("tool_loop"));
    let platform_text = rules
        .iter()
        .find(|rule| rule.get("id").and_then(Value::as_str) == Some("platform_rules"))
        .and_then(|rule| rule.get("text").and_then(Value::as_str))
        .unwrap_or_default();
    assert!(
        platform_text.contains("{{today}}"),
        "unrendered text: {platform_text}"
    );

    // An mcp.write-only admin may read but not edit; PATCH is refused for them.
    let mcp_prompts = get_prompts(&f.app, &f.mcp_a).await?;
    assert_eq!(
        mcp_prompts.get("canEdit"),
        Some(&json!(false)),
        "{mcp_prompts}"
    );
    let policy = with_defaults(base_policy()?, override_patch(MARKER_A, None, false))?;
    let (status, _) = patch_policy_raw(&f.app, &f.mcp_a, &policy, 0).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The owner's override shows with outdated computed against the current revision.
    set_override(&f, MARKER_A, 0).await?;
    let prompts = get_prompts(&f.app, &f.owner_a).await?;
    let override_dto = prompts
        .pointer("/defaults/0/override")
        .ok_or("missing override dto")?;
    assert_eq!(
        override_dto.get("text"),
        Some(&json!(MARKER_A)),
        "{override_dto}"
    );
    assert_eq!(
        override_dto.get("basedOn"),
        Some(&json!("art_direction@3")),
        "{override_dto}"
    );
    assert_eq!(
        override_dto.get("outdated"),
        Some(&json!(false)),
        "{override_dto}"
    );

    corrupt_based_on(&f, "art_direction@1").await?;
    let prompts = get_prompts(&f.app, &f.owner_a).await?;
    let override_dto = prompts
        .pointer("/defaults/0/override")
        .ok_or("missing override dto")?;
    assert_eq!(
        override_dto.get("outdated"),
        Some(&json!(true)),
        "{override_dto}"
    );

    // Cross-tenant: tenant B sees no override and its own persona ids.
    let b_prompts = get_prompts(&f.app, &f.owner_b).await?;
    assert_eq!(
        b_prompts.pointer("/defaults/0/override"),
        Some(&Value::Null),
        "{b_prompts}"
    );
    let b_just_id = b_prompts.pointer("/personas/0/agentId").cloned();
    let a_just_id = prompts.pointer("/personas/0/agentId").cloned();
    assert!(
        b_just_id.is_some() && a_just_id.is_some() && b_just_id != a_just_id,
        "{b_prompts}"
    );
    Ok(())
}

#[tokio::test]
async fn preview_grants_publication_csrf_and_shape() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    set_override(&f, MARKER_A, 0).await?;
    let prompts = get_prompts(&f.app, &f.owner_a).await?;
    let just_chat_id: Uuid = serde_json::from_value(
        prompts
            .pointer("/personas/0/agentId")
            .cloned()
            .ok_or("missing Just Chat id")?,
    )?;

    // Owner preview with canvases on: override block after </default_style>, org rev token.
    let (status, body) = preview(&f, &f.owner_a, just_chat_id, true).await?;
    assert_eq!(status, StatusCode::OK, "owner preview: {body}");
    let text = body.get("text").and_then(Value::as_str).unwrap_or_default();
    assert!(text.starts_with("<platform_rules>"), "{text}");
    let style_close = text.find("</default_style>").unwrap_or(usize::MAX);
    let block_pos = text
        .find("<organization_canvas_style>")
        .unwrap_or(usize::MAX);
    assert!(
        style_close < block_pos,
        "override must follow </default_style>: {text}"
    );
    assert!(
        text.contains(&format!(
            "<organization_canvas_style>\n{MARKER_A}\n</organization_canvas_style>"
        )),
        "{text}"
    );
    assert!(
        text.contains("This replaces the house canvas style above. Platform rules still apply."),
        "{text}"
    );
    assert!(
        !text.contains("Visual craft for `react` and `html`"),
        "registry art leaked: {text}"
    );
    let craft_pos = text
        .find("When the user names no format")
        .unwrap_or(usize::MAX);
    assert!(
        craft_pos < style_close,
        "canvas craft stays in default_style: {text}"
    );
    let revs = body
        .get("promptRevs")
        .and_then(Value::as_array)
        .ok_or("missing promptRevs array")?;
    for expected in [
        "platform_rules@1",
        "artifact_contract@7",
        "default_style@1",
        "just_chat@1",
        "canvas_craft@2",
    ] {
        assert!(
            revs.iter().any(|rev| rev.as_str() == Some(expected)),
            "missing {expected}: {revs:?}"
        );
    }
    let org_rev = revs
        .iter()
        .filter_map(Value::as_str)
        .find(|rev| rev.starts_with("art_direction@org:"))
        .ok_or("missing art_direction@org rev")?;
    let digest = org_rev
        .strip_prefix("art_direction@org:")
        .unwrap_or_default();
    assert_eq!(digest.len(), 8, "{org_rev}");
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()), "{org_rev}");
    assert!(
        !revs
            .iter()
            .any(|rev| rev.as_str() == Some("art_direction@3")),
        "{revs:?}"
    );

    // Canvases off: no art direction and no override.
    let (status, body) = preview(&f, &f.owner_a, just_chat_id, false).await?;
    assert_eq!(status, StatusCode::OK, "canvases-off preview: {body}");
    let text = body.get("text").and_then(Value::as_str).unwrap_or_default();
    assert!(text.contains("turned Prism canvases off"), "{text}");
    assert!(!text.contains(MARKER_A), "{text}");
    assert!(!text.contains("<organization_canvas_style>"), "{text}");

    // A private agent: an mcp.write admin without a View grant gets 404 (mutation guard);
    // granting View makes the same request succeed. The owner control previews it either way.
    let agent = json_expect(
        &f.app,
        Method::POST,
        "/v1/agents",
        &f.owner_a,
        Some(json!({"name": "Private Preview", "systemPrompt": "PRIVMARK persona."})),
        StatusCode::OK,
    )
    .await?;
    let private_id: Uuid = serde_json::from_value(agent.get("id").cloned().ok_or("agent id")?)?;
    let (status, body) = preview(&f, &f.owner_a, private_id, true).await?;
    assert_eq!(status, StatusCode::OK, "owner previews own agent: {body}");
    assert!(
        body.get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains("PRIVMARK"),
        "{body}"
    );
    let (status, _) = preview(&f, &f.mcp_a, private_id, true).await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "ungranted admin must not preview a private agent"
    );
    {
        let mut tx = f
            .pool
            .begin_tenant(f.tenant_a, Some(f.owner_a_user))
            .await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "agent",
            private_id,
            PrincipalKind::User,
            f.mcp_a_user.as_uuid(),
            AccessLevel::View,
        )
        .await?;
        tx.commit().await?;
    }
    let (status, _) = preview(&f, &f.mcp_a, private_id, true).await?;
    assert_eq!(status, StatusCode::OK, "granted viewer previews the agent");

    // Unpublished (no published version), unknown id, and another tenant's agent: all 404.
    {
        let mut tx = f
            .pool
            .begin_tenant(f.tenant_a, Some(f.owner_a_user))
            .await?;
        sqlx::query("UPDATE agents SET published_version_id = NULL WHERE id = $1")
            .bind(private_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let (status, _) = preview(&f, &f.owner_a, private_id, true).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "unpublished agent preview");
    let (status, _) = preview(&f, &f.owner_a, Uuid::now_v7(), true).await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "unknown agent preview");
    let b_prompts = get_prompts(&f.app, &f.owner_b).await?;
    let b_just_id: Uuid = serde_json::from_value(
        b_prompts
            .pointer("/personas/0/agentId")
            .cloned()
            .ok_or("B just chat id")?,
    )?;
    let (status, _) = preview(&f, &f.owner_a, b_just_id, true).await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another tenant's agent preview"
    );

    // Cookie transport: a cross-origin Origin is rejected; the allowed Origin (and Bearer
    // above) pass, so the 403 is the CSRF check and not a blanket refusal.
    let (_, cookie) =
        SessionService::issue_cookie_session(&f.pool, f.tenant_a, f.owner_a_user, "web").await?;
    let preview_body = json!({"agentId": just_chat_id, "canvases": true});
    let cross_origin = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/admin/ai-policy/prompt-preview")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie}"))
                .header(header::ORIGIN, "https://evil.example")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(preview_body.to_string()))?,
        )
        .await?;
    assert_eq!(cross_origin.status(), StatusCode::FORBIDDEN);
    let allowed_origin = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/v1/admin/ai-policy/prompt-preview")
                .header(header::COOKIE, format!("{COOKIE_NAME}={cookie}"))
                .header(header::ORIGIN, "https://app.rantai.ai")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(preview_body.to_string()))?,
        )
        .await?;
    assert_eq!(allowed_origin.status(), StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn canvas_override_reaches_answer_paths_but_never_the_router() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    set_override(&f, MARKER_A, 0).await?;

    // Normal turn: the answer request carries the override block; the decision request
    // (positive control: it was recorded) never does.
    let chat = create_chat(&f.app, &f.owner_a, json!({"title": "Reach"})).await?;
    f.stub.enqueue_decision()?;
    let decisions_before = f.stub.decision_requests()?.len();
    let before = f.stub.chat_count()?;
    let sse = post_message(&f.app, &f.owner_a, chat, json!({"content": "hello reach"})).await?;
    assert!(sse.contains("event: done"), "{sse}");
    let fresh = f.stub.chat_since(before)?;
    assert!(
        fresh
            .iter()
            .any(|r| r.contains(MARKER_A) && r.contains("<organization_canvas_style>")),
        "chat answer missing override: {fresh:?}"
    );
    let decisions = f.stub.decision_requests()?;
    assert!(
        decisions.len() > decisions_before,
        "positive control: no decision request recorded"
    );
    for req in &decisions {
        assert!(
            !req.contains(MARKER_A),
            "decision request leaked the override: {req}"
        );
        assert!(
            !req.contains("<organization_canvas_style>"),
            "decision leaked the block: {req}"
        );
    }

    // Agent test.
    let agent = json_expect(
        &f.app,
        Method::POST,
        "/v1/agents",
        &f.owner_a,
        Some(json!({"name": "Reach Agent", "systemPrompt": "PATH-AGENT persona."})),
        StatusCode::OK,
    )
    .await?;
    let agent_id: Uuid = serde_json::from_value(agent.get("id").cloned().ok_or("agent id")?)?;
    let before = f.stub.chat_count()?;
    let res = call(
        &f.app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/test"),
        &f.owner_a,
        Some(json!({"content": "test hello"})),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let _ = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    let test_reqs = f.stub.chat_since(before)?;
    assert!(
        test_reqs
            .iter()
            .any(|r| r.contains(MARKER_A) && r.contains("PATH-AGENT")),
        "agent test missing override: {test_reqs:?}"
    );

    // Eval run.
    json_expect(
        &f.app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/evals/cases"),
        &f.owner_a,
        Some(json!({"name": "case1", "prompt": "eval hello", "expectedContains": ["stub"]})),
        StatusCode::CREATED,
    )
    .await?;
    let before = f.stub.chat_count()?;
    let res = call(
        &f.app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/evals/run"),
        &f.owner_a,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::ACCEPTED);
    let _ = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    // The run executes on the job queue now; process it deterministically.
    assert!(
        agents_server::routes_prisms_billing::run_next_eval_job_in_tenant(
            &f.state,
            Some(f.tenant_a)
        )
        .await?,
        "eval job should be claimed"
    );
    let eval_reqs = f.stub.chat_since(before)?;
    assert!(
        eval_reqs.iter().any(|r| r.contains(MARKER_A)),
        "eval run missing override: {eval_reqs:?}"
    );
    Ok(())
}

#[tokio::test]
async fn same_version_tenants_each_get_only_their_canvas_override() -> TestResult {
    let Some(f) = fixture().await? else {
        return Ok(());
    };
    let saved_a = set_override(&f, MARKER_A, 0).await?;
    let policy_b = with_defaults(base_policy()?, override_patch(MARKER_B, None, false))?;
    let (status, saved_b) = patch_policy_raw(&f.app, &f.owner_b, &policy_b, 0).await?;
    assert_eq!(status, StatusCode::OK, "tenant B override: {saved_b}");
    assert_eq!(policy_version(&saved_a)?, 1);
    assert_eq!(
        policy_version(&saved_b)?,
        1,
        "both tenants at policy version 1"
    );

    let chat_a = create_chat(&f.app, &f.owner_a, json!({"title": "A"})).await?;
    let chat_b = create_chat(&f.app, &f.owner_b, json!({"title": "B"})).await?;
    for (token, chat, own, other) in [
        (&f.owner_a, chat_a, MARKER_A, MARKER_B),
        (&f.owner_b, chat_b, MARKER_B, MARKER_A),
        (&f.owner_a, chat_a, MARKER_A, MARKER_B),
        (&f.owner_b, chat_b, MARKER_B, MARKER_A),
    ] {
        f.stub.enqueue_decision()?;
        let before = f.stub.chat_count()?;
        let sse = post_message(&f.app, token, chat, json!({"content": "hello"})).await?;
        assert!(sse.contains("event: done"), "turn did not finish: {sse}");
        let fresh = f.stub.chat_since(before)?;
        assert!(!fresh.is_empty(), "no chat request recorded");
        for req in &fresh {
            assert!(
                req.contains(own),
                "request missing own override {own}: {req}"
            );
            assert!(
                !req.contains(other),
                "request leaked other tenant's override: {req}"
            );
        }
    }
    Ok(())
}
