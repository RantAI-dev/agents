//! Live PostgreSQL 18 + real local MCP server tests for Pipeline Wave 3:
//! durable, versioned, resumable pipelines.
//!
//! Covers: persist-before-remote-I/O, the atomic step claim that makes a concurrent resume a
//! `409` instead of a double execution, `forceApproval` composition with the live MCP approval
//! policy, idempotent starts, immutable `pipeline_versions` snapshots, authz-epoch revocation,
//! cancellation, and KB scope intersection.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::extract::Json as AxumJson;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

// -----------------------------------------------------------------------------
// Mock MCP server (real HTTP, per-tool call counters)
// -----------------------------------------------------------------------------

#[derive(Default)]
struct MockState {
    read_a_calls: AtomicUsize,
    write_b_calls: AtomicUsize,
}

fn tool_listing() -> Vec<Value> {
    vec![
        json!({
            "name": "read_a",
            "description": "Read a value",
            "inputSchema": { "type": "object", "properties": { "input": { "type": "string" } } }
        }),
        json!({
            "name": "write_b",
            "description": "Write a value",
            "inputSchema": { "type": "object", "properties": { "input": { "type": "string" } } }
        }),
    ]
}

async fn mcp_handler(
    axum::extract::State(state): axum::extract::State<Arc<MockState>>,
    AxumJson(req): AxumJson<Value>,
) -> Response {
    let id = req.get("id").cloned().unwrap_or_else(|| json!(1));
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2025-03-26",
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "wave3-mock", "version": "1.0.0" }
        }),
        "tools/list" => json!({ "tools": tool_listing() }),
        "tools/call" => {
            let name = req
                .pointer("/params/name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let args = req
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match name.as_str() {
                "read_a" => {
                    state.read_a_calls.fetch_add(1, Ordering::SeqCst);
                }
                "write_b" => {
                    state.write_b_calls.fetch_add(1, Ordering::SeqCst);
                }
                _ => {}
            }
            json!({
                "isError": false,
                "content": [{ "type": "text", "text": format!("{name}_OK {args}") }]
            })
        }
        _ => json!({}),
    };
    AxumJson(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response()
}

async fn spawn_mock() -> TestResult<(String, Arc<MockState>)> {
    let state = Arc::new(MockState::default());
    let app = Router::new()
        .route("/mcp", axum::routing::post(mcp_handler))
        .with_state(Arc::clone(&state));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((format!("http://{addr}"), state))
}

// -----------------------------------------------------------------------------
// Fixture
// -----------------------------------------------------------------------------

struct Fixture {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    owner_id: UserId,
    owner: String,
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
        let pool = DbPool::connect(&app_url, 6).await?;
        let tenant = TenantId::new();
        let owner_id = UserId::new();
        let slug = format!("wave3-{}", Uuid::now_v7().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Pipeline Wave 3')")
            .bind(tenant.as_uuid())
            .bind(&slug)
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
            .bind(owner_id.as_uuid())
            .bind(format!("{}-{slug}@example.test", owner_id.as_uuid()))
            .execute(migrator.raw_pool())
            .await?;
        {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let admin =
                RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                 VALUES ($1, $2, $3, 'admin')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(owner_id.as_uuid())
            .execute(tx.conn())
            .await?;
            RbacStore::assign_role(&mut tx, owner_id, admin, None).await?;
            tx.commit().await?;
        }
        {
            // The tenant write floor would escalate any tool whose name reads as a write on its
            // own, which hides whether the *pipeline step's* `requiresApproval` is composed in.
            // Turning it off isolates exactly that composition, which is the bug under test.
            let mut tx = pool.begin_tenant(tenant, Some(owner_id)).await?;
            sqlx::query(
                "INSERT INTO tenant_mcp_policies (tenant_id, require_approval_for_writes) \
                 VALUES ($1, false) \
                 ON CONFLICT (tenant_id) DO UPDATE SET require_approval_for_writes = false",
            )
            .bind(tenant.as_uuid())
            .execute(tx.conn())
            .await?;
            tx.commit().await?;
        }
        let owner = token(&pool, tenant, owner_id).await?;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            allow_loopback_mcp_for_tests: true,
            ..AppState::default()
        });
        Ok(Some(Self {
            app,
            pool,
            tenant,
            owner_id,
            owner,
        }))
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, Value)> {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", self.owner))
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
        let res = self.app.clone().oneshot(req).await?;
        let status = res.status();
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        let value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)?
        };
        Ok((status, value))
    }

    async fn expect(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<Value> {
        let (actual, value) = self.send(method.clone(), path, body).await?;
        assert_eq!(actual, status, "{method} {path}: {value}");
        Ok(value)
    }

    /// Registers and syncs the mock MCP server, then flips both tools to `automatic`.
    async fn mcp_server(&self, base: &str) -> TestResult<(Uuid, Value)> {
        let created = self
            .expect(
                Method::POST,
                "/v1/mcp/servers",
                Some(json!({
                    "name": "Wave 3 MCP",
                    "endpointUrl": format!("{base}/mcp"),
                    "credentialMode": "tenant_service",
                })),
                StatusCode::CREATED,
            )
            .await?;
        let server_id = id(&created)?;
        let synced = self
            .expect(
                Method::POST,
                &format!("/v1/mcp/servers/{server_id}/sync"),
                None,
                StatusCode::OK,
            )
            .await?;
        for name in ["read_a", "write_b"] {
            let tool_id = tool_id(&synced, name)?;
            self.expect(
                Method::PATCH,
                &format!("/v1/mcp/servers/{server_id}/tools/{tool_id}"),
                Some(json!({ "approvalPolicy": "automatic" })),
                StatusCode::OK,
            )
            .await?;
        }
        Ok((server_id, synced))
    }

    async fn bump_authz_epoch(&self) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner_id))
            .await?;
        sqlx::query(
            "UPDATE tenant_memberships SET authz_epoch = authz_epoch + 1 \
             WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(self.tenant.as_uuid())
        .bind(self.owner_id.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn token(pool: &DbPool, tenant: TenantId, user: UserId) -> TestResult<String> {
    Ok(
        SessionService::issue_bearer_session(pool, tenant, user, ClientKind::Mobile, "ios")
            .await?
            .access_token,
    )
}

fn id(value: &Value) -> TestResult<Uuid> {
    Ok(serde_json::from_value(
        value.get("id").ok_or("missing id")?.clone(),
    )?)
}

fn tool<'a>(server: &'a Value, name: &str) -> TestResult<&'a Value> {
    server
        .get("tools")
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("toolName").and_then(Value::as_str) == Some(name))
        })
        .ok_or_else(|| format!("missing tool {name} in {server}").into())
}

fn tool_id(server: &Value, name: &str) -> TestResult<Uuid> {
    id(tool(server, name)?)
}

fn at<'a>(value: &'a Value, pointer: &str) -> TestResult<&'a Value> {
    value
        .pointer(pointer)
        .ok_or_else(|| format!("missing {pointer} in {value}").into())
}

fn step_status(run: &Value, index: usize) -> TestResult<&str> {
    Ok(at(run, &format!("/stepStates/{index}/status"))?
        .as_str()
        .ok_or("step status is not a string")?)
}

fn calls(state: &MockState) -> (usize, usize) {
    (
        state.read_a_calls.load(Ordering::SeqCst),
        state.write_b_calls.load(Ordering::SeqCst),
    )
}

// -----------------------------------------------------------------------------
// 1. Three-step pause/resume + P1 policy composition
// -----------------------------------------------------------------------------

#[tokio::test]
async fn paused_run_resumes_after_the_approved_step_and_never_repeats_step_zero() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mock().await?;
    let (server_id, synced) = f.mcp_server(&base).await?;
    let read_a = tool_id(&synced, "read_a")?;
    let write_b = tool_id(&synced, "write_b")?;

    let pipeline = f
        .expect(
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Pause and resume",
                "steps": [
                    { "name": "read", "toolName": "mcp:read_a",
                      "serverId": server_id, "toolId": read_a },
                    // The tool's own policy is `automatic`; only the step's gate may pause it.
                    { "name": "write", "toolName": "mcp:write_b",
                      "serverId": server_id, "toolId": write_b, "requiresApproval": true },
                    { "name": "report", "toolName": "echo" }
                ]
            })),
            StatusCode::CREATED,
        )
        .await?;
    let pipeline_id = id(&pipeline)?;

    let run = f
        .expect(
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": "ticket-42" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&run, "/status")?.as_str(),
        Some("awaiting_approval"),
        "{run}"
    );
    assert_eq!(step_status(&run, 0)?, "succeeded");
    assert_eq!(step_status(&run, 1)?, "awaiting_approval");
    assert_eq!(step_status(&run, 2)?, "pending");
    let invocation_id = at(&run, "/stepStates/1/invocationId")?
        .as_str()
        .ok_or("paused step has no durable invocation id")?
        .to_owned();
    assert_eq!(calls(&mock), (1, 0), "write_b must not run before consent");

    // The durable row is keyed by the run and step, not by a fresh per-attempt uuid.
    let stored: (String, String) = {
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.owner_id)).await?;
        let row =
            sqlx::query_as("SELECT origin_kind, origin_call_id FROM mcp_invocations WHERE id = $1")
                .bind(Uuid::parse_str(&invocation_id)?)
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;
        row
    };
    assert_eq!(stored.0, "pipeline");
    assert_eq!(stored.1, format!("{}:1", id(&run)?));

    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation_id}/decision"),
        Some(json!({ "decision": "approved" })),
        StatusCode::OK,
    )
    .await?;

    let resumed = f
        .expect(
            Method::POST,
            &format!("/v1/pipeline-runs/{}/resume", id(&run)?),
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&resumed, "/status")?.as_str(),
        Some("succeeded"),
        "{resumed}"
    );
    for index in 0..3 {
        assert_eq!(step_status(&resumed, index)?, "succeeded", "{resumed}");
    }
    // The resumed run replays step 0's stored output instead of calling upstream again.
    assert_eq!(
        calls(&mock),
        (1, 1),
        "step 0 must not be repeated on resume"
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 2. Idempotency and concurrent resume
// -----------------------------------------------------------------------------

#[tokio::test]
async fn idempotent_starts_and_concurrent_resumes_execute_the_step_exactly_once() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let (base, mock) = spawn_mock().await?;
    let (server_id, synced) = f.mcp_server(&base).await?;
    let read_a = tool_id(&synced, "read_a")?;
    let write_b = tool_id(&synced, "write_b")?;

    let pipeline = f
        .expect(
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Idempotent",
                "steps": [
                    { "name": "read", "toolName": "mcp:read_a",
                      "serverId": server_id, "toolId": read_a },
                    { "name": "write", "toolName": "mcp:write_b",
                      "serverId": server_id, "toolId": write_b, "requiresApproval": true }
                ]
            })),
            StatusCode::CREATED,
        )
        .await?;
    let pipeline_id = id(&pipeline)?;
    let path = format!("/v1/pipelines/{pipeline_id}/runs");

    let first = f
        .expect(
            Method::POST,
            &path,
            Some(json!({ "input": "t-1", "idempotencyKey": "idem-1" })),
            StatusCode::OK,
        )
        .await?;
    let replay = f
        .expect(
            Method::POST,
            &path,
            Some(json!({ "input": "t-1", "idempotencyKey": "idem-1" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(id(&first)?, id(&replay)?, "replay must return the same run");
    assert_eq!(
        at(&replay, "/idempotencyKey")?.as_str(),
        Some("idem-1"),
        "{replay}"
    );
    assert_eq!(
        calls(&mock),
        (1, 0),
        "an idempotent replay must not re-execute"
    );

    let invocation_id = at(&first, "/stepStates/1/invocationId")?
        .as_str()
        .ok_or("missing invocation id")?
        .to_owned();
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation_id}/decision"),
        Some(json!({ "decision": "approved" })),
        StatusCode::OK,
    )
    .await?;

    let run_id = id(&first)?;
    let resume_path = format!("/v1/pipeline-runs/{run_id}/resume");
    let (left, right) = tokio::join!(
        f.send(Method::POST, &resume_path, Some(json!({}))),
        f.send(Method::POST, &resume_path, Some(json!({}))),
    );
    let (left_status, left_body) = left?;
    let (right_status, right_body) = right?;
    let statuses = [left_status, right_status];
    let succeeded = statuses.iter().filter(|s| **s == StatusCode::OK).count();
    assert_eq!(
        succeeded, 1,
        "exactly one resume may win: {left_body} {right_body}"
    );
    let loser = if left_status == StatusCode::OK {
        right_status
    } else {
        left_status
    };
    assert_eq!(loser, StatusCode::CONFLICT, "{left_body} {right_body}");
    // The M3 invariant: the gated upstream call happened exactly once across both attempts.
    assert_eq!(
        calls(&mock),
        (1, 1),
        "concurrent resume must not double-execute"
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 3. Immutable versions, revocation, cancellation, and KB scope intersection
// -----------------------------------------------------------------------------

#[tokio::test]
async fn pinned_versions_epoch_revocation_cancel_and_kb_scope_intersection() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };

    // --- (a) a v1 run keeps executing v1 after the pipeline is edited to v2 -------------------
    let pipeline = f
        .expect(
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Versioned",
                "steps": [
                    { "name": "start", "toolName": "echo" },
                    { "name": "confirm", "toolName": "echo", "requiresApproval": true },
                    { "name": "tail_v1", "toolName": "echo" }
                ]
            })),
            StatusCode::CREATED,
        )
        .await?;
    let pipeline_id = id(&pipeline)?;
    let paused = f
        .expect(
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": "v1" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(step_status(&paused, 1)?, "awaiting_approval");
    assert_eq!(at(&paused, "/pipelineVersion")?.as_i64(), Some(1));

    let updated = f
        .expect(
            Method::PATCH,
            &format!("/v1/pipelines/{pipeline_id}"),
            Some(json!({
                "name": "Versioned v2",
                "steps": [
                    { "name": "start", "toolName": "echo" },
                    { "name": "confirm", "toolName": "echo", "requiresApproval": true }
                ]
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&updated, "/version")?.as_i64(), Some(2), "{updated}");

    let resumed = f
        .expect(
            Method::POST,
            &format!("/v1/pipeline-runs/{}/resume", id(&paused)?),
            Some(json!({ "approvedStepIndices": [1] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&resumed, "/status")?.as_str(),
        Some("succeeded"),
        "{resumed}"
    );
    assert_eq!(at(&resumed, "/pipelineVersion")?.as_i64(), Some(1));
    assert_eq!(
        at(&resumed, "/stepStates")?.as_array().map(Vec::len),
        Some(3),
        "the run must execute v1's three steps, not v2's two"
    );

    // --- (b) an authz-epoch bump fails the run without touching the upstream ------------------
    let (base, mock) = spawn_mock().await?;
    let (server_id, synced) = f.mcp_server(&base).await?;
    let read_a = tool_id(&synced, "read_a")?;
    let write_b = tool_id(&synced, "write_b")?;
    let revocable = f
        .expect(
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Revocable",
                "steps": [
                    { "name": "read", "toolName": "mcp:read_a",
                      "serverId": server_id, "toolId": read_a },
                    { "name": "write", "toolName": "mcp:write_b",
                      "serverId": server_id, "toolId": write_b, "requiresApproval": true }
                ]
            })),
            StatusCode::CREATED,
        )
        .await?;
    let revocable_id = id(&revocable)?;
    let gated = f
        .expect(
            Method::POST,
            &format!("/v1/pipelines/{revocable_id}/runs"),
            Some(json!({ "input": "t-9" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(step_status(&gated, 1)?, "awaiting_approval");
    let invocation_id = at(&gated, "/stepStates/1/invocationId")?
        .as_str()
        .ok_or("missing invocation id")?
        .to_owned();
    f.expect(
        Method::POST,
        &format!("/v1/mcp/requests/{invocation_id}/decision"),
        Some(json!({ "decision": "approved" })),
        StatusCode::OK,
    )
    .await?;
    f.bump_authz_epoch().await?;
    let revoked = f
        .expect(
            Method::POST,
            &format!("/v1/pipeline-runs/{}/resume", id(&gated)?),
            Some(json!({})),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&revoked, "/status")?.as_str(),
        Some("failed"),
        "{revoked}"
    );
    assert_eq!(step_status(&revoked, 1)?, "failed");
    assert_eq!(
        at(&revoked, "/errorSummary")?.as_str(),
        Some("Authorization revoked")
    );
    assert_eq!(
        calls(&mock),
        (1, 0),
        "a revoked resume must never execute the step"
    );

    // --- (c) cancelling a paused run preserves succeeded steps --------------------------------
    let cancellable = f
        .expect(
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Cancellable",
                "steps": [
                    { "name": "start", "toolName": "echo" },
                    { "name": "confirm", "toolName": "echo", "requiresApproval": true }
                ]
            })),
            StatusCode::CREATED,
        )
        .await?;
    let cancellable_id = id(&cancellable)?;
    let waiting = f
        .expect(
            Method::POST,
            &format!("/v1/pipelines/{cancellable_id}/runs"),
            Some(json!({ "input": "stop" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(step_status(&waiting, 1)?, "awaiting_approval");
    let cancelled = f
        .expect(
            Method::POST,
            &format!("/v1/pipeline-runs/{}/cancel", id(&waiting)?),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&cancelled, "/status")?.as_str(), Some("cancelled"));
    assert_eq!(step_status(&cancelled, 0)?, "succeeded");
    assert_eq!(step_status(&cancelled, 1)?, "cancelled");
    let conflicted = f
        .send(
            Method::POST,
            &format!("/v1/pipeline-runs/{}/cancel", id(&waiting)?),
            None,
        )
        .await?;
    assert_eq!(conflicted.0, StatusCode::CONFLICT, "{}", conflicted.1);

    // --- (d) a step's `kbIds` narrows the search and never widens it -------------------------
    let kb_a = f
        .expect(
            Method::POST,
            "/v1/kb",
            Some(json!({ "name": "KB A" })),
            StatusCode::CREATED,
        )
        .await?;
    let kb_b = f
        .expect(
            Method::POST,
            "/v1/kb",
            Some(json!({ "name": "KB B" })),
            StatusCode::CREATED,
        )
        .await?;
    let (kb_a_id, kb_b_id) = (id(&kb_a)?, id(&kb_b)?);
    for (kb_id, title, body) in [
        (kb_a_id, "Alpha", "alpha policy handbook for vendors"),
        (kb_b_id, "Beta", "beta policy handbook for vendors"),
    ] {
        f.expect(
            Method::POST,
            &format!("/v1/kb/{kb_id}/documents"),
            Some(json!({
                "title": title,
                "filename": format!("{}.md", title.to_lowercase()),
                "contentText": body
            })),
            StatusCode::CREATED,
        )
        .await?;
    }
    let scoped = f
        .expect(
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Scoped search",
                "steps": [
                    { "name": "search", "toolName": "kb_search", "kbIds": [kb_a_id] }
                ]
            })),
            StatusCode::CREATED,
        )
        .await?;
    let scoped_run = f
        .expect(
            Method::POST,
            &format!("/v1/pipelines/{}/runs", id(&scoped)?),
            Some(json!({ "input": "policy handbook" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&scoped_run, "/status")?.as_str(),
        Some("succeeded"),
        "{scoped_run}"
    );
    let hits = at(&scoped_run, "/stepStates/0/output/hits")?
        .as_array()
        .ok_or("kb_search step produced no hits array")?;
    assert!(
        !hits.is_empty(),
        "the narrowed search must still match: {scoped_run}"
    );
    for hit in hits {
        assert_eq!(
            hit.get("kbId").and_then(Value::as_str),
            Some(kb_a_id.to_string().as_str()),
            "a narrowed step must never surface another KB: {scoped_run}"
        );
    }
    Ok(())
}
