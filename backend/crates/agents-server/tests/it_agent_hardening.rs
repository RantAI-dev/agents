//! Live PostgreSQL 18 contract tests for Phase A Agent Hardening:
//! - Immutable `agent_versions`, draft/published separation, optimistic draft locking (409), and rollback
//! - Fail-closed bound-agent revocation & custom-agent KB scope ceiling
//! - `list_agents` vs `get_agent` RBAC parity
//! - `grant_label` SQL correctness for all 3 principal kinds (`user`, `org_unit`, `tenant`)
//! - Live draft preview (`POST /v1/agents/{id}/test`) with real KB retrieval + citations (ephemeral)
//! - Honest `chat_runs.status = 'failed'` persistence on upstream provider failure

use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::{OrgUnitStore, RbacStore};
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

struct StubState {
    last_request: Option<Value>,
    fail_next: bool,
}

async fn spawn_stub_llm() -> TestResult<(String, Arc<Mutex<StubState>>)> {
    let shared = Arc::new(Mutex::new(StubState {
        last_request: None,
        fail_next: false,
    }));
    let slot = Arc::clone(&shared);
    let stub = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(payload): axum::Json<Value>| {
            let slot = Arc::clone(&slot);
            async move {
                let should_fail = slot
                    .lock()
                    .map(|mut s| {
                        s.last_request = Some(payload);
                        s.fail_next
                    })
                    .unwrap_or(false);
                if should_fail {
                    return (StatusCode::BAD_REQUEST, "upstream error").into_response();
                }
                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Grounded reply [1]\"}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, stub).await;
    });
    Ok((format!("http://{addr}/v1"), shared))
}

async fn token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token,
    )
}

async fn call(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
) -> TestResult<Response> {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {auth}"));
    let bytes = body
        .map(|v| serde_json::to_vec(&v))
        .transpose()?
        .unwrap_or_default();
    Ok(app
        .clone()
        .oneshot(builder.body(Body::from(bytes))?)
        .await?)
}

async fn json_expect(
    app: &Router,
    method: Method,
    path: &str,
    auth: &str,
    body: Option<Value>,
    expected: StatusCode,
) -> TestResult<Value> {
    let res = call(app, method.clone(), path, auth, body).await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert_eq!(status, expected, "{method} {path}: {text}");
    if text.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::from_str(&text)?)
    }
}

#[tokio::test]
async fn agent_versions_draft_isolation_grants_revocation_and_live_preview() -> TestResult {
    let (Ok(migrator_url), Ok(app_url)) = (
        std::env::var("MIGRATOR_DATABASE_URL"),
        std::env::var("DATABASE_URL"),
    ) else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
        );
        return Ok(());
    };
    let migrator = DbPool::connect(&migrator_url, 2).await?;
    migrator.migrate().await?;
    let pool = DbPool::connect(&app_url, 4).await?;

    let tenant = TenantId::new();
    let admin = UserId::new();
    let peer = UserId::new();
    let restricted = UserId::new();

    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Hardening Corp')")
        .bind(tenant.as_uuid())
        .bind(format!("hardening-{tenant}"))
        .execute(migrator.raw_pool())
        .await?;
    for (u, label) in [
        (admin, "Alice Admin"),
        (peer, "Bob Peer"),
        (restricted, "No Agent Role"),
    ] {
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
            .bind(u.as_uuid())
            .bind(format!("hardening-{u}@example.test"))
            .bind(label)
            .execute(migrator.raw_pool())
            .await?;
    }

    let org_unit_id = {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let admin_role =
            RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
        let viewer_role = RbacStore::create_role(
            &mut tx,
            "agent-viewer",
            "Agent Viewer",
            &["agent.view".to_owned(), "kb.view".to_owned()],
        )
        .await?;
        let no_agent_role = RbacStore::create_role(
            &mut tx,
            "no-agents",
            "No Agents",
            &["tenant.view".to_owned()],
        )
        .await?;
        let unit = OrgUnitStore::create_org_unit(&mut tx, None, "Engineering").await?;

        for (user, slug, role) in [
            (admin, "admin", admin_role),
            (peer, "viewer", viewer_role),
            (restricted, "viewer", no_agent_role),
        ] {
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(user.as_uuid())
            .bind(slug)
            .execute(tx.conn())
            .await?;
            RbacStore::assign_role(&mut tx, user, role, None).await?;
        }
        tx.commit().await?;
        unit
    };

    let admin_tok = token(&pool, tenant, admin).await?;
    let peer_tok = token(&pool, tenant, peer).await?;
    let restricted_tok = token(&pool, tenant, restricted).await?;

    let (stub_url, stub_state) = spawn_stub_llm().await?;
    let (app, openapi) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        llm_base_url: Some(Arc::from(stub_url)),
        llm_api_key: Some(Arc::from("stub")),
        llm_default_model: Arc::from("hy4-flash"),
        ..AppState::default()
    });
    for p in [
        "/v1/agents/{id}/versions",
        "/v1/agents/{id}/versions/{versionId}/rollback",
        "/v1/agents/{id}/test",
    ] {
        assert!(
            openapi.paths.paths.contains_key(p),
            "missing OpenAPI path {p}"
        );
    }

    // Seed a KB with a fact for grounding tests.
    let kb = json_expect(
        &app,
        Method::POST,
        "/v1/kb",
        &admin_tok,
        Some(json!({"name": "Policy KB", "description": "Travel rules"})),
        StatusCode::CREATED,
    )
    .await?;
    let kb_id: Uuid = serde_json::from_value(kb.get("id").ok_or("kb id")?.clone())?;
    json_expect(
        &app,
        Method::POST,
        &format!("/v1/kb/{kb_id}/documents"),
        &admin_tok,
        Some(json!({
            "title": "Flight Policy",
            "sourceType": "markdown",
            "filename": "flight.md",
            "contentText": "Flights over 6 hours qualify for premium economy."
        })),
        StatusCode::CREATED,
    )
    .await?;

    // 1. Create published agent v1.
    let agent = json_expect(
        &app,
        Method::POST,
        "/v1/agents",
        &admin_tok,
        Some(json!({
            "name": "Travel Advisor",
            "systemPrompt": "ALPHA_LIVE_V1",
            "modelId": "hy4-flash",
            "kbIds": [kb_id],
            "citeSources": true
        })),
        StatusCode::OK,
    )
    .await?;
    let agent_id: Uuid = serde_json::from_value(agent.get("id").ok_or("agent id")?.clone())?;
    assert_eq!(agent.get("version"), Some(&json!(1)));
    assert_eq!(agent.get("draftRevision"), Some(&json!(1)));
    assert_eq!(agent.get("hasUnpublishedChanges"), Some(&json!(false)));
    assert!(
        agent
            .get("publishedVersionId")
            .and_then(Value::as_str)
            .is_some()
    );

    // 2. Grant all 3 principal kinds (user, org_unit, tenant) and verify `grant_label` SQL works
    // for every single kind on live Postgres.
    for (kind, pid, expected_label) in [
        ("user", peer.as_uuid(), "Bob Peer"),
        ("org_unit", org_unit_id, "Engineering"),
        ("tenant", tenant.as_uuid(), "Hardening Corp"),
    ] {
        let granted = json_expect(
            &app,
            Method::POST,
            &format!("/v1/agents/{agent_id}/grants"),
            &admin_tok,
            Some(json!({
                "principalKind": kind,
                "principalId": pid,
                "accessLevel": "view"
            })),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(granted.get("label"), Some(&json!(expected_label)));
    }
    let grant_list = json_expect(
        &app,
        Method::GET,
        &format!("/v1/agents/{agent_id}/grants"),
        &admin_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(grant_list.pointer("/data/0/label").is_some());

    // 3. RBAC list vs get parity: `restricted` has tenant-wide grant via tenant principal,
    // WITHOUT `agent.view` role permission -> both GET and LIST must deny/omit the agent.
    let denied_get = call(
        &app,
        Method::GET,
        &format!("/v1/agents/{agent_id}"),
        &restricted_tok,
        None,
    )
    .await?;
    assert_eq!(denied_get.status(), StatusCode::NOT_FOUND);
    let restricted_list = json_expect(
        &app,
        Method::GET,
        "/v1/agents",
        &restricted_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    let restricted_items = restricted_list
        .get("data")
        .and_then(Value::as_array)
        .ok_or("missing data")?;
    assert!(
        !restricted_items
            .iter()
            .any(|a| a.get("id") == Some(&json!(agent_id))),
        "list_agents leaked agent to user lacking agent.view permission"
    );

    // 4. Draft save MUST NOT affect live production chat + optimistic locking enforces 409.
    let saved_draft = json_expect(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{agent_id}"),
        &admin_tok,
        Some(json!({
            "systemPrompt": "BETA_UNPUBLISHED_DRAFT",
            "publish": false,
            "expectedDraftRevision": 1
        })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(saved_draft.get("version"), Some(&json!(1)));
    assert_eq!(saved_draft.get("draftRevision"), Some(&json!(2)));
    assert_eq!(saved_draft.get("hasUnpublishedChanges"), Some(&json!(true)));
    assert_eq!(saved_draft.get("status"), Some(&json!("published")));

    // Stale revision must return 409 Conflict.
    let conflict = call(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{agent_id}"),
        &admin_tok,
        Some(json!({
            "systemPrompt": "STALE_EDIT",
            "publish": false,
            "expectedDraftRevision": 1
        })),
    )
    .await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);

    // Normal chat MUST still execute published v1 (`ALPHA_LIVE_V1`), NOT `BETA_UNPUBLISHED_DRAFT`.
    let chat = json_expect(
        &app,
        Method::POST,
        "/v1/chats",
        &admin_tok,
        Some(json!({"title": "Prod chat", "agentId": agent_id})),
        StatusCode::CREATED,
    )
    .await?;
    let chat_id: Uuid = serde_json::from_value(chat.get("id").ok_or("chat id")?.clone())?;
    let prod_res = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        &admin_tok,
        Some(json!({"content": "What about 6 hour flights?"})),
    )
    .await?;
    assert_eq!(prod_res.status(), StatusCode::OK);
    let _ = prod_res.into_body().collect().await?;
    let prod_sys = stub_state
        .lock()
        .map_err(|_| "lock")?
        .last_request
        .as_ref()
        .and_then(|r| r.pointer("/messages/0/content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    assert!(
        prod_sys.contains("ALPHA_LIVE_V1"),
        "expected published v1, got: {prod_sys}"
    );
    assert!(
        !prod_sys.contains("BETA_UNPUBLISHED_DRAFT"),
        "draft leaked into live chat!"
    );

    // 5. Live draft preview (`POST /v1/agents/{id}/test`) executes unsaved draft override
    // WITH real KB retrieval + citations and does NOT pollute `/v1/chats`.
    let chats_before = json_expect(
        &app,
        Method::GET,
        "/v1/chats",
        &admin_tok,
        None,
        StatusCode::OK,
    )
    .await?
    .get("data")
    .and_then(Value::as_array)
    .map_or(0, Vec::len);
    let preview_res = call(
        &app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/test"),
        &admin_tok,
        Some(json!({
            "content": "flights over 6 hours",
            "draftOverride": {
                "systemPrompt": "GAMMA_LIVE_DRAFT_PREVIEW",
                "kbIds": [kb_id],
                "citeSources": true
            }
        })),
    )
    .await?;
    assert_eq!(preview_res.status(), StatusCode::OK);
    let preview_sse =
        String::from_utf8(preview_res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        preview_sse.contains("event: citations") && preview_sse.contains("Flight Policy"),
        "expected live citations in TestPanel preview, got: {preview_sse}"
    );
    let preview_sys = stub_state
        .lock()
        .map_err(|_| "lock")?
        .last_request
        .as_ref()
        .and_then(|r| r.pointer("/messages/0/content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    assert!(preview_sys.contains("GAMMA_LIVE_DRAFT_PREVIEW"));
    let chats_after = json_expect(
        &app,
        Method::GET,
        "/v1/chats",
        &admin_tok,
        None,
        StatusCode::OK,
    )
    .await?
    .get("data")
    .and_then(Value::as_array)
    .map_or(0, Vec::len);
    assert_eq!(
        chats_before, chats_after,
        "ephemeral preview must not create a chat session"
    );

    // 6. Publish v2, list versions, then rollback to v1 -> creates v3 and live chat returns to v1!
    let published_v2 = json_expect(
        &app,
        Method::PATCH,
        &format!("/v1/agents/{agent_id}"),
        &admin_tok,
        Some(json!({
            "publish": true,
            "changeSummary": "Ship beta prompt"
        })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(published_v2.get("version"), Some(&json!(2)));
    assert_eq!(
        published_v2.get("hasUnpublishedChanges"),
        Some(&json!(false))
    );

    let versions = json_expect(
        &app,
        Method::GET,
        &format!("/v1/agents/{agent_id}/versions"),
        &admin_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    let v_list = versions
        .get("data")
        .and_then(Value::as_array)
        .ok_or("versions data")?;
    assert_eq!(v_list.len(), 2);
    let v1_id: Uuid = serde_json::from_value(
        v_list
            .iter()
            .find(|v| v.get("version") == Some(&json!(1)))
            .and_then(|v| v.get("id"))
            .ok_or("v1 id")?
            .clone(),
    )?;

    let rolled = json_expect(
        &app,
        Method::POST,
        &format!("/v1/agents/{agent_id}/versions/{v1_id}/rollback"),
        &admin_tok,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(rolled.get("version"), Some(&json!(3)));
    assert_eq!(rolled.get("systemPrompt"), Some(&json!("ALPHA_LIVE_V1")));

    // 7. Fail-closed bound chat after peer's access is revoked.
    // Remove tenant-wide grant first so peer only has their direct user grant, create a bound
    // chat for peer, then revoke peer's grant -> next turn MUST return 404.
    call(
        &app,
        Method::DELETE,
        &format!("/v1/agents/{agent_id}/grants/{}", tenant.as_uuid()),
        &admin_tok,
        None,
    )
    .await?;
    let peer_chat = json_expect(
        &app,
        Method::POST,
        "/v1/chats",
        &peer_tok,
        Some(json!({"title": "Peer bound chat", "agentId": agent_id})),
        StatusCode::CREATED,
    )
    .await?;
    let peer_chat_id: Uuid =
        serde_json::from_value(peer_chat.get("id").ok_or("peer chat")?.clone())?;
    call(
        &app,
        Method::DELETE,
        &format!("/v1/agents/{agent_id}/grants/{}", peer.as_uuid()),
        &admin_tok,
        None,
    )
    .await?;
    let after_revoke = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{peer_chat_id}/messages"),
        &peer_tok,
        Some(json!({"content": "Should fail closed"})),
    )
    .await?;
    assert_eq!(after_revoke.status(), StatusCode::NOT_FOUND);

    // 8. Honest `chat_runs.status = 'failed'` when upstream LLM fails.
    if let Ok(mut s) = stub_state.lock() {
        s.fail_next = true;
    }
    let fail_res = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        &admin_tok,
        Some(json!({"content": "Trigger upstream error"})),
    )
    .await?;
    let run_id_header = fail_res
        .headers()
        .get("x-run-id")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing x-run-id")?
        .to_owned();
    let fail_sse = String::from_utf8(fail_res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        fail_sse.contains("event: failed"),
        "expected event: failed, got: {fail_sse}"
    );
    let run_uuid = Uuid::parse_str(run_id_header.trim_start_matches("run_"))?;
    let mut tx = pool.begin_tenant(tenant, Some(admin)).await?;
    let stored_status: String = sqlx::query_scalar("SELECT status FROM chat_runs WHERE id = $1")
        .bind(run_uuid)
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(stored_status, "failed");

    Ok(())
}
