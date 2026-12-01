//! Live PostgreSQL 18 + real local MCP server tests for Pipeline hardening (Wave B).
//!
//! Each test pins one invariant that a same-tenant reader, a concurrent cancel, a crashed worker or
//! a mutable pipeline definition could otherwise break:
//!
//! | Test | Invariant broken if it fails |
//! |---|---|
//! | `same_tenant_viewers_never_see_another_runners_outputs` | step outputs, step errors, the run error summary and the idempotency key are runner-scoped |
//! | `restricted_empty_kb_scope_survives_pause_and_resume` | `kbScopeIds: []` stays empty across a pause; it never widens to every visible KB |
//! | `typed_input_mapping_binds_typed_json_arguments` | `inputMapping` placeholders resolve to typed JSON, and a broken template is rejected at authoring time |
//! | `a_late_completion_never_overwrites_a_cancelled_run` | a fenced completion cannot resurrect a cancelled run |
//! | `expired_leases_fail_side_effects_and_reclaim_pure_steps` | a wedged write is never silently re-executed; a wedged pure step is reclaimed |
//! | `missing_version_snapshot_fails_instead_of_falling_back` | a run executes strictly its pinned `pipeline_versions` snapshot |
//!
//! The raw `rows_affected == 0` assertion for a stale fencing token lives in
//! `pipeline_store::tests::a_stale_fencing_token_cannot_complete_a_cancelled_step`, because that
//! write is not reachable through HTTP; the integration test above proves the same property through
//! the real engine by cancelling a genuinely in-flight step.

use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::{AccessLevel, PrincipalKind, RbacStore};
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
// Mock MCP server: records every received argument object, real HTTP
// -----------------------------------------------------------------------------

#[derive(Default)]
struct MockState {
    calls: Mutex<Vec<(String, Value)>>,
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
        // The typed-mapping target: a closed schema, so an argument of the wrong JSON type fails.
        json!({
            "name": "mapped",
            "description": "Typed mapping target",
            "inputSchema": {
                "type": "object",
                "properties": { "q": { "type": "string" }, "count": { "type": "integer" } },
                "required": ["q", "count"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "report",
            "description": "Mapping report target",
            "inputSchema": {
                "type": "object",
                "properties": { "prev_id": { "type": "string" }, "summary": { "type": "string" } },
                "required": ["prev_id", "summary"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "slow_write",
            "description": "A slow write, for the cancel race",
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
            "serverInfo": { "name": "hardening-mock", "version": "1.0.0" }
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
            if let Ok(mut guard) = state.calls.lock() {
                guard.push((name.clone(), args.clone()));
            }
            if name == "slow_write" {
                // Long enough that the test can cancel the run while this call is in flight.
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            json!({
                "isError": false,
                "content": [{ "type": "text", "text": format!("{name}_OK") }],
                "structuredContent": {
                    "id": format!("{name}-id"),
                    "label": format!("{name}-label"),
                }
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

fn recorded(state: &MockState, tool: &str) -> Vec<Value> {
    state
        .calls
        .lock()
        .map(|guard| {
            guard
                .iter()
                .filter(|(name, _)| name == tool)
                .map(|(_, args)| args.clone())
                .collect()
        })
        .unwrap_or_default()
}

// -----------------------------------------------------------------------------
// Fixture: one tenant, two members (runner + same-tenant viewer), one mock server
// -----------------------------------------------------------------------------

struct Fixture {
    app: Router,
    pool: DbPool,
    tenant: TenantId,
    runner_id: UserId,
    viewer_id: UserId,
    runner: String,
    viewer: String,
    mock: Arc<MockState>,
    server_id: Uuid,
    tools: Vec<(String, Uuid)>,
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
        let (runner_id, viewer_id) = (UserId::new(), UserId::new());
        let slug = format!("hardening-{}", Uuid::now_v7().simple());
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Pipeline Hardening')")
            .bind(tenant.as_uuid())
            .bind(&slug)
            .execute(migrator.raw_pool())
            .await?;
        for (user, name) in [(runner_id, "Runner"), (viewer_id, "Viewer")] {
            sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
                .bind(user.as_uuid())
                .bind(format!("{}-{slug}@example.test", user.as_uuid()))
                .bind(format!("{name} {slug}"))
                .execute(migrator.raw_pool())
                .await?;
        }
        {
            let mut tx = pool.begin_tenant(tenant, None).await?;
            let admin =
                RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
            // Both members hold a tenant-wide admin role, which is the point: the viewer *can* see
            // the pipeline and its run metadata, so only the runner-scoped projection stands
            // between them and the runner's step outputs.
            for user in [runner_id, viewer_id] {
                sqlx::query(
                    "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
                     VALUES ($1, $2, $3, 'admin')",
                )
                .bind(Uuid::now_v7())
                .bind(tenant.as_uuid())
                .bind(user.as_uuid())
                .execute(tx.conn())
                .await?;
                RbacStore::assign_role(&mut tx, user, admin, None).await?;
            }
            tx.commit().await?;
        }
        {
            // The tenant write floor would escalate every `unknown`-capability tool into an approval,
            // which would hide whether a pipeline step's own gate is being composed in.
            let mut tx = pool.begin_tenant(tenant, Some(runner_id)).await?;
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
        let runner = token(&pool, tenant, runner_id).await?;
        let viewer = token(&pool, tenant, viewer_id).await?;
        let (app, _) = build_router_and_openapi(AppState {
            db: Some(pool.clone()),
            allow_loopback_mcp_for_tests: true,
            ..AppState::default()
        });
        let (base, mock) = spawn_mock().await?;
        let mut fixture = Self {
            app,
            pool,
            tenant,
            runner_id,
            viewer_id,
            runner,
            viewer,
            mock,
            server_id: Uuid::nil(),
            tools: Vec::new(),
        };
        let (server_id, synced) = fixture.mcp_server(&base).await?;
        fixture.server_id = server_id;
        fixture.tools = ["read_a", "write_b", "mapped", "report", "slow_write"]
            .iter()
            .map(|name| tool_id(&synced, name).map(|id| ((*name).to_owned(), id)))
            .collect::<TestResult<Vec<_>>>()?;
        Ok(Some(fixture))
    }

    fn tool(&self, name: &str) -> TestResult<Uuid> {
        self.tools
            .iter()
            .find(|(tool, _)| tool == name)
            .map(|(_, id)| *id)
            .ok_or_else(|| format!("missing tool {name}").into())
    }

    /// Registers and syncs the mock MCP server, then flips every tool to `automatic`.
    async fn mcp_server(&self, base: &str) -> TestResult<(Uuid, Value)> {
        let created = self
            .expect_as(
                &self.runner,
                Method::POST,
                "/v1/mcp/servers",
                Some(json!({
                    "name": "Hardening MCP",
                    "endpointUrl": format!("{base}/mcp"),
                    "credentialMode": "tenant_service",
                })),
                StatusCode::CREATED,
            )
            .await?;
        let server_id = id(&created)?;
        let synced = self
            .expect_as(
                &self.runner,
                Method::POST,
                &format!("/v1/mcp/servers/{server_id}/sync"),
                None,
                StatusCode::OK,
            )
            .await?;
        for name in ["read_a", "write_b", "mapped", "report", "slow_write"] {
            let tool_id = tool_id(&synced, name)?;
            self.expect_as(
                &self.runner,
                Method::PATCH,
                &format!("/v1/mcp/servers/{server_id}/tools/{tool_id}"),
                Some(json!({ "approvalPolicy": "automatic" })),
                StatusCode::OK,
            )
            .await?;
        }
        Ok((server_id, synced))
    }

    async fn send_as(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, Value)> {
        send_with(self.app.clone(), token.to_owned(), method, path, body).await
    }

    async fn expect_as(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: Option<Value>,
        status: StatusCode,
    ) -> TestResult<Value> {
        let (actual, value) = self.send_as(token, method.clone(), path, body).await?;
        assert_eq!(actual, status, "{method} {path}: {value}");
        Ok(value)
    }

    /// Creates a pipeline as the runner and returns its id.
    async fn pipeline(&self, name: &str, steps: Value) -> TestResult<Uuid> {
        let created = self
            .expect_as(
                &self.runner,
                Method::POST,
                "/v1/pipelines",
                Some(json!({ "name": name, "steps": steps })),
                StatusCode::CREATED,
            )
            .await?;
        id(&created)
    }

    /// Shares a pipeline with the same-tenant viewer at `view` level, so the projection below is
    /// the only thing between them and the runner's step outputs.
    async fn share_pipeline(&self, pipeline_id: Uuid) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.runner_id))
            .await?;
        RbacStore::upsert_resource_grant(
            &mut tx,
            "pipeline",
            pipeline_id,
            PrincipalKind::User,
            self.viewer_id.as_uuid(),
            AccessLevel::View,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Forces one step row into a wedged `running` state, as a crashed worker would leave it.
    async fn wedge_step(
        &self,
        run_id: Uuid,
        step_index: i32,
        attempt: i32,
        fencing_token: i64,
        lease_in_past: bool,
    ) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.runner_id))
            .await?;
        let updated = sqlx::query(
            "UPDATE pipeline_run_steps \
             SET status = 'running', attempt = $3, fencing_token = $4, \
                 lease_owner = $5, \
                 lease_expires_at = CASE WHEN $6 THEN now() - interval '5 minutes' \
                                         ELSE now() + interval '10 minutes' END, \
                 updated_at = now() \
             WHERE run_id = $1 AND step_index = $2",
        )
        .bind(run_id)
        .bind(step_index)
        .bind(attempt)
        .bind(fencing_token)
        .bind(self.runner_id.as_uuid())
        .bind(lease_in_past)
        .execute(tx.conn())
        .await?;
        assert_eq!(updated.rows_affected(), 1);
        tx.commit().await?;
        Ok(())
    }

    async fn step_row(
        &self,
        run_id: Uuid,
        step_index: i32,
    ) -> TestResult<(String, i32, i64, Value)> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.runner_id))
            .await?;
        let row: (String, i32, i64, Option<sqlx::types::Json<Value>>) = sqlx::query_as(
            "SELECT status, attempt, fencing_token, output_json FROM pipeline_run_steps \
             WHERE run_id = $1 AND step_index = $2",
        )
        .bind(run_id)
        .bind(step_index)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        Ok((
            row.0,
            row.1,
            row.2,
            row.3.map(|json| json.0).unwrap_or(Value::Null),
        ))
    }

    async fn run_status(&self, run_id: Uuid) -> TestResult<String> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.runner_id))
            .await?;
        let status: String = sqlx::query_scalar("SELECT status FROM pipeline_runs WHERE id = $1")
            .bind(run_id)
            .fetch_one(tx.conn())
            .await?;
        tx.commit().await?;
        Ok(status)
    }

    async fn wait_for_step_status(
        &self,
        run_id: Uuid,
        step_index: i32,
        status: &str,
    ) -> TestResult<()> {
        for _ in 0..300 {
            if self.step_row(run_id, step_index).await?.0 == status {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Err(format!("step {step_index} never reached {status}").into())
    }
}

/// Sends one request with an explicit token, returning plain `Send` types so it can run in a task.
async fn send_with(
    app: Router,
    token: String,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> TestResult<(StatusCode, Value)> {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?;
    let res = app.oneshot(req).await?;
    let status = res.status();
    let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    let value = if text.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text)?
    };
    Ok((status, value))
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

fn step_output(run: &Value, index: usize) -> TestResult<&Value> {
    at(run, &format!("/stepStates/{index}/output"))
}

// -----------------------------------------------------------------------------
// 1. Runner-scoped projection
// -----------------------------------------------------------------------------

#[tokio::test]
async fn same_tenant_viewers_never_see_another_runners_outputs() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let pipeline_id = f
        .pipeline(
            "Runner scoped",
            json!([
                { "name": "start", "toolName": "echo" },
                { "name": "confirm", "toolName": "echo", "requiresApproval": true }
            ]),
        )
        .await?;
    f.share_pipeline(pipeline_id).await?;
    let run = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": "RUNNER-SECRET-42", "idempotencyKey": "secret-key-42" })),
            StatusCode::OK,
        )
        .await?;
    let run_id = id(&run)?;
    assert_eq!(step_status(&run, 1)?, "awaiting_approval", "{run}");
    assert_eq!(step_output(&run, 0)?, &json!("RUNNER-SECRET-42"));

    // (a) The runner sees the real output on both the single-run and the list endpoint.
    let own = f
        .expect_as(
            &f.runner,
            Method::GET,
            &format!("/v1/pipeline-runs/{run_id}"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(step_output(&own, 0)?, &json!("RUNNER-SECRET-42"), "{own}");
    assert_ne!(at(&own, "/outputsRedacted")?, &json!(true), "{own}");
    let own_list = f
        .expect_as(
            &f.runner,
            Method::GET,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&own_list, "/data/0/stepStates/0/output")?,
        &json!("RUNNER-SECRET-42")
    );

    // (b) A same-tenant colleague gets metadata only — on both endpoints.
    let other = f
        .expect_as(
            &f.viewer,
            Method::GET,
            &format!("/v1/pipeline-runs/{run_id}"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(step_output(&other, 0)?, &Value::Null, "{other}");
    assert_eq!(step_status(&other, 0)?, "succeeded", "{other}");
    assert_eq!(at(&other, "/outputsRedacted")?, &json!(true), "{other}");
    assert_eq!(at(&other, "/idempotencyKey")?, &Value::Null, "{other}");
    let other_list = f
        .expect_as(
            &f.viewer,
            Method::GET,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&other_list, "/data/0/stepStates/0/output")?,
        &Value::Null,
        "{other_list}"
    );
    assert_eq!(
        at(&other_list, "/data/0/outputsRedacted")?,
        &json!(true),
        "{other_list}"
    );

    // (c) A colleague can never resume the runner's paused run (it would inherit their approvals).
    let denied = f
        .send_as(
            &f.viewer,
            Method::POST,
            &format!("/v1/pipeline-runs/{run_id}/resume"),
            Some(json!({ "approvedStepIndices": [1] })),
        )
        .await?;
    assert_eq!(denied.0, StatusCode::FORBIDDEN, "{}", denied.1);
    let unchanged = f
        .expect_as(
            &f.runner,
            Method::GET,
            &format!("/v1/pipeline-runs/{run_id}"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        step_status(&unchanged, 1)?,
        "awaiting_approval",
        "{unchanged}"
    );

    // (d) The runner's own resume still works, so the 403 above was not a broken route.
    let resumed = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{run_id}/resume"),
            Some(json!({ "approvedStepIndices": [1] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&resumed, "/status")?.as_str(),
        Some("succeeded"),
        "{resumed}"
    );

    // (e) Error detail is runner-scoped too.
    let failing = f
        .pipeline(
            "Failing",
            json!([{ "name": "boom", "toolName": "not_a_tool" }]),
        )
        .await?;
    f.share_pipeline(failing).await?;
    let failed_run = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{failing}/runs"),
            Some(json!({ "input": "x" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&failed_run, "/status")?.as_str(), Some("failed"));
    let failed_view = f
        .expect_as(
            &f.viewer,
            Method::GET,
            &format!("/v1/pipeline-runs/{}", id(&failed_run)?),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&failed_view, "/stepStates/0/error")?,
        &Value::Null,
        "{failed_view}"
    );
    assert_eq!(
        at(&failed_view, "/errorSummary")?.as_str(),
        Some("Run did not succeed; details are visible only to its runner"),
        "{failed_view}"
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 2. Restricted (empty) KB scope survives pause and resume
// -----------------------------------------------------------------------------

#[tokio::test]
async fn restricted_empty_kb_scope_survives_pause_and_resume() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let kb = f
        .expect_as(
            &f.runner,
            Method::POST,
            "/v1/kb",
            Some(json!({ "name": "Policy KB" })),
            StatusCode::CREATED,
        )
        .await?;
    let kb_id = id(&kb)?;
    f.expect_as(
        &f.runner,
        Method::POST,
        &format!("/v1/kb/{kb_id}/documents"),
        Some(json!({
            "title": "Vendor policy",
            "filename": "vendor-policy.md",
            "contentText": "vendor policy handbook escalation matrix"
        })),
        StatusCode::CREATED,
    )
    .await?;

    let pipeline_id = f
        .pipeline(
            "Scoped after pause",
            json!([
                { "name": "confirm", "toolName": "echo", "requiresApproval": true },
                { "name": "search", "toolName": "kb_search" }
            ]),
        )
        .await?;

    // (a) Positive control: with no `kbScopeIds` the same pipeline finds the document, so an empty
    // result below can only come from the scope, never from a missing index.
    let open_run = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": "vendor policy handbook" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        step_status(&open_run, 0)?,
        "awaiting_approval",
        "{open_run}"
    );
    let open = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{}/resume", id(&open_run)?),
            Some(json!({ "approvedStepIndices": [0] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&open, "/status")?.as_str(), Some("succeeded"), "{open}");
    let matches = at(&open, "/stepStates/1/output/hits")?
        .as_array()
        .ok_or("no hits array")?
        .len();
    assert!(matches > 0, "unrestricted run must match: {open}");

    // (b) `kbScopeIds: []` — restricted to nothing, paused on step 0, resumed after the pause.
    let restricted_run = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": "vendor policy handbook", "kbScopeIds": [] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        step_status(&restricted_run, 0)?,
        "awaiting_approval",
        "{restricted_run}"
    );
    let resumed = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{}/resume", id(&restricted_run)?),
            Some(json!({ "approvedStepIndices": [0] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&resumed, "/status")?.as_str(),
        Some("succeeded"),
        "{resumed}"
    );
    let hits = at(&resumed, "/stepStates/1/output/hits")?
        .as_array()
        .ok_or("no hits array")?;
    assert!(
        hits.is_empty(),
        "an empty restricted scope must never widen on resume: {resumed}"
    );

    // The persisted mode is what made that durable, not the in-memory request.
    let mode: String = {
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.runner_id)).await?;
        let mode: String =
            sqlx::query_scalar("SELECT kb_scope_mode FROM pipeline_runs WHERE id = $1")
                .bind(id(&restricted_run)?)
                .fetch_one(tx.conn())
                .await?;
        tx.commit().await?;
        mode
    };
    assert_eq!(mode, "restricted");
    Ok(())
}

// -----------------------------------------------------------------------------
// 3. Typed input mapping
// -----------------------------------------------------------------------------

#[tokio::test]
async fn typed_input_mapping_binds_typed_json_arguments() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let mapped_tool = f.tool("mapped")?;
    let report_tool = f.tool("report")?;
    let server_id = f.server_id;

    let pipeline_id = f
        .pipeline(
            "Typed mapping",
            json!([
                {
                    "name": "map",
                    "toolName": "mcp:mapped",
                    "serverId": server_id,
                    "toolId": mapped_tool,
                    "inputMapping": { "q": "{{input.topic}}", "count": "{{input.limit}}" }
                },
                {
                    "name": "report",
                    "toolName": "mcp:report",
                    "serverId": server_id,
                    "toolId": report_tool,
                    "inputMapping": {
                        "prev_id": "{{steps.0.structuredContent.id}}",
                        "summary": "Done: {{prev.structuredContent.label}}"
                    }
                }
            ]),
        )
        .await?;
    let run = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": { "topic": "incident", "limit": 7 } })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&run, "/status")?.as_str(), Some("succeeded"), "{run}");

    let mapped_calls = recorded(&f.mock, "mapped");
    assert_eq!(mapped_calls.len(), 1, "{run}");
    let mapped_args = mapped_calls.first().ok_or("mapped was not called")?;
    assert_eq!(mapped_args.get("q"), Some(&json!("incident")));
    // The integer must arrive as an integer: the mock's schema declares `count: integer`, so a
    // stringified placeholder would have been rejected by the schema validator.
    assert_eq!(mapped_args.get("count"), Some(&json!(7)));

    let report_calls = recorded(&f.mock, "report");
    assert_eq!(report_calls.len(), 1, "{run}");
    let report_args = report_calls.first().ok_or("report was not called")?;
    assert_eq!(report_args.get("prev_id"), Some(&json!("mapped-id")));
    assert_eq!(
        report_args.get("summary"),
        Some(&json!("Done: mapped-label"))
    );

    // A template that references a step that has not run is rejected at authoring time.
    let forward = f
        .send_as(
            &f.runner,
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Forward reference",
                "steps": [{
                    "name": "map",
                    "toolName": "mcp:mapped",
                    "serverId": server_id,
                    "toolId": mapped_tool,
                    "inputMapping": { "q": "{{steps.2.structuredContent.id}}", "count": 1 }
                }]
            })),
        )
        .await?;
    assert_eq!(forward.0, StatusCode::BAD_REQUEST, "{}", forward.1);

    // An MCP step's mapping must produce an object, because its arguments are a JSON object.
    let scalar = f
        .send_as(
            &f.runner,
            Method::POST,
            "/v1/pipelines",
            Some(json!({
                "name": "Scalar mapping",
                "steps": [{
                    "name": "map",
                    "toolName": "mcp:mapped",
                    "serverId": server_id,
                    "toolId": mapped_tool,
                    "inputMapping": "{{input.topic}}"
                }]
            })),
        )
        .await?;
    assert_eq!(scalar.0, StatusCode::BAD_REQUEST, "{}", scalar.1);
    Ok(())
}

// -----------------------------------------------------------------------------
// 4. Fenced completion vs a concurrent cancel
// -----------------------------------------------------------------------------

#[tokio::test]
async fn a_late_completion_never_overwrites_a_cancelled_run() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let slow_tool = f.tool("slow_write")?;
    let pipeline_id = f
        .pipeline(
            "Slow write",
            json!([{
                "name": "write",
                "toolName": "mcp:slow_write",
                "serverId": f.server_id,
                "toolId": slow_tool
            }]),
        )
        .await?;

    // The run request is genuinely in flight while we cancel it. The task body only carries `Send`
    // types, so it can be spawned.
    let app = f.app.clone();
    let path = format!("/v1/pipelines/{pipeline_id}/runs");
    let token = f.runner.clone();
    let handle = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri(&path)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::from(json!({ "input": "race" }).to_string()))
            .map_err(|err| err.to_string())?;
        // `Router`'s service error is `Infallible`, so there is nothing to propagate here.
        let res = app
            .oneshot(req)
            .await
            .unwrap_or_else(|never| match never {});
        let status = res.status();
        let bytes = res
            .into_body()
            .collect()
            .await
            .map_err(|err| err.to_string())?
            .to_bytes()
            .to_vec();
        let text = String::from_utf8(bytes).map_err(|err| err.to_string())?;
        let value: Value = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).map_err(|err| err.to_string())?
        };
        Ok::<(StatusCode, Value), String>((status, value))
    });

    // Cancel only once the step really holds the lease, so the race is on the completion, not the
    // claim. The run id is discovered from the run list rather than guessed.
    let mut run_id = None;
    for _ in 0..300 {
        let listing = f
            .expect_as(
                &f.runner,
                Method::GET,
                &format!("/v1/pipelines/{pipeline_id}/runs"),
                None,
                StatusCode::OK,
            )
            .await?;
        if let Some(first) = listing
            .get("data")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .and_then(|row| row.get("id"))
            .and_then(Value::as_str)
            .and_then(|raw| Uuid::parse_str(raw).ok())
        {
            run_id = Some(first);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let run_id = run_id.ok_or("the run was never created")?;
    f.wait_for_step_status(run_id, 0, "running").await?;

    let cancelled = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{run_id}/cancel"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&cancelled, "/status")?.as_str(),
        Some("cancelled"),
        "{cancelled}"
    );

    let (status, body) = handle.await??;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        at(&body, "/status")?.as_str(),
        Some("cancelled"),
        "the late worker must report the real state: {body}"
    );

    // The decisive assertions: the cancelled run and step were never resurrected, and the late
    // success output never landed.
    assert_eq!(f.run_status(run_id).await?, "cancelled");
    let (step_status_db, _attempt, _fence, output) = f.step_row(run_id, 0).await?;
    assert_eq!(step_status_db, "cancelled");
    assert_eq!(
        output,
        Value::Null,
        "a fenced-out completion must not write output"
    );
    // ...and the upstream call really happened once, so this was a race and not a skipped step.
    assert_eq!(recorded(&f.mock, "slow_write").len(), 1);
    Ok(())
}

// -----------------------------------------------------------------------------
// 5. Expired lease recovery
// -----------------------------------------------------------------------------

#[tokio::test]
async fn expired_leases_fail_side_effects_and_reclaim_pure_steps() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let write_tool = f.tool("write_b")?;

    // --- (a) A wedged side-effecting step is never re-executed -------------------------------
    let side_effect_pipeline = f
        .pipeline(
            "Side effect",
            json!([
                { "name": "confirm", "toolName": "echo", "requiresApproval": true },
                {
                    "name": "write",
                    "toolName": "mcp:write_b",
                    "serverId": f.server_id,
                    "toolId": write_tool
                }
            ]),
        )
        .await?;
    let paused = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{side_effect_pipeline}/runs"),
            Some(json!({ "input": "incident" })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(step_status(&paused, 1)?, "pending", "{paused}");
    let run_id = id(&paused)?;
    // Simulate a worker that died mid-call: the step is `running` with a lease that expired.
    f.wedge_step(run_id, 1, 1, 9, true).await?;
    let recovered = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{run_id}/resume"),
            Some(json!({ "approvedStepIndices": [0] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&recovered, "/status")?.as_str(),
        Some("failed"),
        "{recovered}"
    );
    assert_eq!(
        step_status(&recovered, 1)?,
        "outcome_unknown",
        "{recovered}"
    );
    assert_eq!(
        at(&recovered, "/errorSummary")?.as_str(),
        Some("A step's remote outcome is unknown after its execution lease expired"),
        "{recovered}"
    );
    assert!(
        recorded(&f.mock, "write_b").is_empty(),
        "an expired side-effecting step must never be re-executed: {recovered}"
    );
    let (db_status, _attempt, _fence, _output) = f.step_row(run_id, 1).await?;
    assert_eq!(db_status, "outcome_unknown");

    // --- (b) A wedged pure step is reclaimed with a fresh attempt ----------------------------
    let pure_pipeline = f
        .pipeline(
            "Pure retry",
            json!([
                { "name": "confirm", "toolName": "echo", "requiresApproval": true },
                { "name": "tail", "toolName": "echo" }
            ]),
        )
        .await?;
    let pure_paused = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{pure_pipeline}/runs"),
            Some(json!({ "input": "retry-me" })),
            StatusCode::OK,
        )
        .await?;
    let pure_run_id = id(&pure_paused)?;
    assert_eq!(step_status(&pure_paused, 0)?, "awaiting_approval");
    f.wedge_step(pure_run_id, 0, 1, 4, true).await?;
    let reclaimed = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{pure_run_id}/resume"),
            Some(json!({ "approvedStepIndices": [0] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&reclaimed, "/status")?.as_str(),
        Some("succeeded"),
        "{reclaimed}"
    );
    assert_eq!(step_status(&reclaimed, 0)?, "succeeded", "{reclaimed}");
    // The claim after the reclaim bumped the attempt again (1 from the wedge, +1 from the resume).
    assert_eq!(
        at(&reclaimed, "/stepStates/0/attempt")?.as_i64(),
        Some(2),
        "{reclaimed}"
    );
    let (_, db_attempt, db_fence, _) = f.step_row(pure_run_id, 0).await?;
    assert_eq!(db_attempt, 2);
    assert_eq!(
        db_fence, 5,
        "the reclaim must have incremented the fencing token"
    );
    Ok(())
}

// -----------------------------------------------------------------------------
// 6. Strict version pinning
// -----------------------------------------------------------------------------

#[tokio::test]
async fn missing_version_snapshot_fails_instead_of_falling_back() -> TestResult {
    let Some(f) = Fixture::new().await? else {
        return Ok(());
    };
    let pipeline_id = f
        .pipeline(
            "Pinned v1",
            json!([
                { "name": "start", "toolName": "echo" },
                { "name": "confirm", "toolName": "echo", "requiresApproval": true }
            ]),
        )
        .await?;
    let paused = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": "v1" })),
            StatusCode::OK,
        )
        .await?;
    let run_id = id(&paused)?;
    assert_eq!(step_status(&paused, 1)?, "awaiting_approval");
    assert_eq!(at(&paused, "/pipelineVersion")?.as_i64(), Some(1));

    // Editing the pipeline to v2 must not reach the in-flight v1 run.
    let updated = f
        .expect_as(
            &f.runner,
            Method::PATCH,
            &format!("/v1/pipelines/{pipeline_id}"),
            Some(json!({
                "name": "Pinned v2",
                "steps": [{ "name": "only", "toolName": "echo", "requiresApproval": true }]
            })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(at(&updated, "/version")?.as_i64(), Some(2), "{updated}");
    let resumed = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{run_id}/resume"),
            Some(json!({ "approvedStepIndices": [1] })),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        at(&resumed, "/status")?.as_str(),
        Some("succeeded"),
        "{resumed}"
    );
    assert_eq!(
        at(&resumed, "/stepStates")?.as_array().map(Vec::len),
        Some(2),
        "the run must execute v1's two steps, not v2's one"
    );

    // With the snapshot gone there is no safe definition left, so the run fails loudly instead of
    // silently executing v2's mutable `pipelines.steps_json`.
    let second = f
        .expect_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipelines/{pipeline_id}/runs"),
            Some(json!({ "input": "v2" })),
            StatusCode::OK,
        )
        .await?;
    let second_id = id(&second)?;
    let second_version = at(&second, "/pipelineVersion")?
        .as_i64()
        .ok_or("no version")?;
    {
        let mut tx = f.pool.begin_tenant(f.tenant, Some(f.runner_id)).await?;
        let deleted =
            sqlx::query("DELETE FROM pipeline_versions WHERE pipeline_id = $1 AND version = $2")
                .bind(pipeline_id)
                .bind(i32::try_from(second_version)?)
                .execute(tx.conn())
                .await?;
        assert_eq!(deleted.rows_affected(), 1);
        tx.commit().await?;
    }
    let broken = f
        .send_as(
            &f.runner,
            Method::POST,
            &format!("/v1/pipeline-runs/{second_id}/resume"),
            Some(json!({ "approvedStepIndices": [0] })),
        )
        .await?;
    assert_eq!(
        broken.0,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a missing snapshot must fail explicitly: {}",
        broken.1
    );
    // Nothing ran: the run is still exactly where it paused.
    let untouched = f
        .expect_as(
            &f.runner,
            Method::GET,
            &format!("/v1/pipeline-runs/{second_id}"),
            None,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(
        step_status(&untouched, 0)?,
        "awaiting_approval",
        "{untouched}"
    );
    assert_eq!(
        at(&untouched, "/status")?.as_str(),
        Some("awaiting_approval")
    );
    Ok(())
}
