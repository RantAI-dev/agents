//! Agent Evals v2 contract tests: async multi-trial runs on the job queue, rubric judging via
//! the loopback stub LLM, the shared publish check, stale-run reconcile, tenancy/authorization
//! negative controls with owner positive controls, and concurrency proofs.

use crate::common::*;

use std::error::Error;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kernel::{TenantId, UserId};
use agents_server::{
    AppState, build_router_and_openapi, routes_prisms_billing::run_next_eval_job_in_tenant,
};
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

#[derive(Debug, Clone, Copy, PartialEq)]
enum JudgeMode {
    MetAll,
    UnmetFirst,
    Malformed,
    MissingIndex,
    DuplicateIndex,
    OutOfRange,
    NonBoolean,
}

struct Stub {
    base_url: String,
    mode: Arc<Mutex<JudgeMode>>,
    judge_calls: Arc<AtomicUsize>,
}

fn criteria_count(payload: &Value) -> usize {
    let user_text = payload
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages.iter().rev().find_map(|message| {
                message
                    .get("content")
                    .and_then(Value::as_str)
                    .filter(|_| message.get("role").and_then(Value::as_str) == Some("user"))
            })
        })
        .unwrap_or_default();
    let head = user_text
        .split("Grade the reply")
        .next()
        .unwrap_or_default();
    head.lines()
        .filter(|line| {
            let line = line.trim_start();
            line.chars().next().is_some_and(|c| c.is_ascii_digit()) && line.contains(". ")
        })
        .count()
        .max(1)
}

fn judge_content(mode: JudgeMode, count: usize) -> String {
    let verdicts: Vec<Value> = (1..=count)
        .map(|index| {
            let (index, met) = match mode {
                JudgeMode::UnmetFirst if index == 1 => (index, json!(false)),
                JudgeMode::DuplicateIndex if index == count && count > 1 => (1, json!(true)),
                JudgeMode::OutOfRange if index == count && count > 1 => (count + 1, json!(true)),
                JudgeMode::NonBoolean if index == 1 => (index, json!("true")),
                _ => (index, json!(true)),
            };
            json!({ "index": index, "met": met, "reason": "stub verdict" })
        })
        .collect();
    match mode {
        JudgeMode::Malformed => "this is not json".to_owned(),
        JudgeMode::MissingIndex => {
            serde_json::json!({ "criteria": verdicts.iter().take(count.saturating_sub(1)).collect::<Vec<_>>() })
                .to_string()
        }
        _ => serde_json::json!({ "criteria": verdicts }).to_string(),
    }
}

async fn spawn_stub() -> TestResult<Stub> {
    let mode = Arc::new(Mutex::new(JudgeMode::MetAll));
    let judge_calls = Arc::new(AtomicUsize::new(0));
    let m = Arc::clone(&mode);
    let jc = Arc::clone(&judge_calls);
    let app = Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |axum::Json(payload): axum::Json<Value>| {
            let m = Arc::clone(&m);
            let jc = Arc::clone(&jc);
            async move {
                let content = if payload.get("response_format").is_some() {
                    jc.fetch_add(1, Ordering::SeqCst);
                    let current = m.lock().map(|g| *g).unwrap_or(JudgeMode::MetAll);
                    judge_content(current, criteria_count(&payload))
                } else {
                    "stub answer".to_owned()
                };
                // The agent reply streams in several frames, like a real provider: a trial that
                // blocks on its own event stream hangs here instead of passing.
                let chunks: Vec<String> = if payload.get("response_format").is_some() {
                    vec![content]
                } else {
                    content.split_inclusive(' ').map(str::to_owned).collect()
                };
                let mut sse = String::new();
                for chunk in chunks {
                    let delta = json!({ "choices": [{ "delta": { "content": chunk } }] });
                    sse.push_str(&format!("data: {delta}\n\n"));
                }
                sse.push_str(
                    "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n\
                     data: [DONE]\n\n",
                );
                ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(Stub {
        base_url: format!("http://{addr}/v1"),
        mode,
        judge_calls,
    })
}

struct Fixture {
    pool: DbPool,
    migrator: DbPool,
    state: AppState,
    app: Router,
    tenant: TenantId,
    owner: UserId,
    owner_tok: String,
    stub: Stub,
}

impl Fixture {
    async fn new(with_llm: bool) -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = pg_urls() else {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL and MIGRATOR_DATABASE_URL must be set in CI"
            );
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 8).await?;
        let stub = spawn_stub().await?;
        let state = AppState {
            db: Some(pool.clone()),
            llm_base_url: with_llm.then(|| Arc::from(stub.base_url.as_str())),
            llm_api_key: Some(Arc::from("stub-key")),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state.clone());

        let tenant = TenantId::new();
        let owner = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Evals v2')")
            .bind(tenant.as_uuid())
            .bind(format!("evals-v2-{tenant}"))
            .execute(migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Owner')")
            .bind(owner.as_uuid())
            .bind(format!("owner-{owner}@example.test"))
            .execute(migrator.raw_pool())
            .await?;
        {
            let mut tx = pool.begin_tenant(tenant, Some(owner)).await?;
            let role = RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
            sqlx::query(
                "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
                 VALUES ($1, $2, $3, 'admin', 'active')",
            )
            .bind(Uuid::now_v7())
            .bind(tenant.as_uuid())
            .bind(owner.as_uuid())
            .execute(tx.conn())
            .await?;
            RbacStore::assign_role(&mut tx, owner, role, None).await?;
            tx.commit().await?;
        }
        let owner_tok = token(&pool, tenant, owner).await?;
        Ok(Some(Self {
            pool,
            migrator,
            state,
            app,
            tenant,
            owner,
            owner_tok,
            stub,
        }))
    }

    fn set_judge_mode(&self, mode: JudgeMode) {
        if let Ok(mut guard) = self.stub.mode.lock() {
            *guard = mode;
        }
    }

    async fn second_tenant(&self) -> TestResult<(TenantId, UserId, String)> {
        let tenant = TenantId::new();
        let user = UserId::new();
        sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'Other')")
            .bind(tenant.as_uuid())
            .bind(format!("evals-v2-other-{tenant}"))
            .execute(self.migrator.raw_pool())
            .await?;
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Other')")
            .bind(user.as_uuid())
            .bind(format!("other-{user}@example.test"))
            .execute(self.migrator.raw_pool())
            .await?;
        let mut tx = self.pool.begin_tenant(tenant, Some(user)).await?;
        let role = RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'admin', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        RbacStore::assign_role(&mut tx, user, role, None).await?;
        tx.commit().await?;
        let tok = token(&self.pool, tenant, user).await?;
        Ok((tenant, user, tok))
    }

    async fn viewer(&self) -> TestResult<String> {
        let viewer = UserId::new();
        sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Viewer')")
            .bind(viewer.as_uuid())
            .bind(format!("viewer-{viewer}@example.test"))
            .execute(self.migrator.raw_pool())
            .await?;
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner))
            .await?;
        let role =
            RbacStore::create_role(&mut tx, "viewer", "Viewer", &["agent.view".to_owned()]).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'viewer', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant.as_uuid())
        .bind(viewer.as_uuid())
        .execute(tx.conn())
        .await?;
        RbacStore::assign_role(&mut tx, viewer, role, None).await?;
        // Resource grant so the viewer can read the agent but cannot edit it.
        tx.commit().await?;
        token(&self.pool, self.tenant, viewer).await
    }

    async fn make_agent(&self, name: &str) -> TestResult<(Uuid, i64)> {
        let agent = json_expect(
            &self.app,
            Method::POST,
            "/v1/agents",
            &self.owner_tok,
            Some(json!({
                "name": name,
                "systemPrompt": "Reply concisely.",
                "status": "draft"
            })),
            StatusCode::OK,
        )
        .await?;
        Ok((
            id(&agent)?,
            agent
                .get("draftRevision")
                .and_then(Value::as_i64)
                .ok_or("missing draftRevision")?,
        ))
    }

    async fn create_case_expect(
        &self,
        agent: Uuid,
        body: Value,
        expected: StatusCode,
    ) -> TestResult<Value> {
        json_expect(
            &self.app,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/cases"),
            &self.owner_tok,
            Some(body),
            expected,
        )
        .await
    }

    async fn create_case(&self, agent: Uuid, body: Value) -> TestResult<Value> {
        self.create_case_expect(agent, body, StatusCode::CREATED)
            .await
    }

    async fn start_run(&self, agent: Uuid, trials: Option<i64>) -> TestResult<Response> {
        let body = trials.map(|value| json!({ "trials": value }));
        call(
            &self.app,
            Method::POST,
            &format!("/v1/agents/{agent}/evals/run"),
            &self.owner_tok,
            body,
        )
        .await
    }

    /// Claims and processes jobs for this fixture's tenant until the queue is quiet.
    /// Draining (rather than claiming exactly one) matters when a reconciled or cancelled
    /// run's job is still queued ahead of the run under test.
    async fn execute_one(&self) -> TestResult<bool> {
        let mut processed = false;
        for _ in 0..16 {
            let next = tokio::time::timeout(
                Duration::from_secs(30),
                run_next_eval_job_in_tenant(&self.state, Some(self.tenant)),
            )
            .await
            .map_err(|_| "eval job did not finish within 30s (a trial is stuck)")??;
            if next {
                processed = true;
            } else {
                break;
            }
        }
        Ok(processed)
    }

    async fn get_evals(&self, agent: Uuid) -> TestResult<Value> {
        json_expect(
            &self.app,
            Method::GET,
            &format!("/v1/agents/{agent}/evals"),
            &self.owner_tok,
            None,
            StatusCode::OK,
        )
        .await
    }

    async fn publish(&self, agent: Uuid, rev: i64) -> TestResult<StatusCode> {
        let res = call(
            &self.app,
            Method::PATCH,
            &format!("/v1/agents/{agent}"),
            &self.owner_tok,
            Some(json!({ "publish": true, "expectedDraftRevision": rev, "changeSummary": "gate" })),
        )
        .await?;
        Ok(res.status())
    }

    async fn publish_check(&self, agent: Uuid) -> TestResult<Value> {
        let evals = self.get_evals(agent).await?;
        Ok(evals
            .get("publishCheck")
            .cloned()
            .ok_or("missing publishCheck")?)
    }

    async fn latest_run(&self, agent: Uuid) -> TestResult<Value> {
        let evals = self.get_evals(agent).await?;
        evals
            .get("recentRuns")
            .and_then(Value::as_array)
            .and_then(|runs| runs.first())
            .cloned()
            .ok_or("missing recent run".into())
    }
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

#[tokio::test]
async fn e2e_judge_pass_records_usage_and_satisfies_publish() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, rev) = fx.make_agent("Judge Agent").await?;
    let case = fx
        .create_case(
            agent,
            json!({
                "name": "Bahasa check",
                "prompt": "Jam berapa buka?",
                "history": [
                    { "role": "user", "content": "Halo" },
                    { "role": "assistant", "content": "Halo juga" }
                ],
                "criteria": ["Answers in Indonesian", "Does not promise a discount"],
                "referenceAnswer": "Kami buka jam 8 pagi.",
                "source": "test_panel"
            }),
        )
        .await?;
    assert_eq!(text_of(&case, "source"), Some("test_panel"));
    assert_eq!(
        case.get("history").and_then(Value::as_array).map(Vec::len),
        Some(2)
    );
    assert_eq!(
        case.get("criteria").and_then(Value::as_array).map(Vec::len),
        Some(2)
    );

    let res = fx.start_run(agent, Some(3)).await?;
    let status = res.status();
    let body_text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "start run failed: {body_text}"
    );
    let queued: Value = serde_json::from_str(&body_text)?;
    assert_eq!(text_of(&queued, "status"), Some("queued"));
    assert_eq!(queued.get("trials").and_then(Value::as_i64), Some(3));
    assert_eq!(queued.get("totalTrials").and_then(Value::as_i64), Some(3));

    assert!(
        fx.execute_one().await?,
        "consumer should claim the queued run"
    );

    let evals = fx.get_evals(agent).await?;
    assert!(
        evals.get("activeRun").is_some_and(Value::is_null),
        "evals after execution: {evals}"
    );
    let latest = fx.latest_run(agent).await?;
    assert_eq!(text_of(&latest, "status"), Some("passed"));
    assert_eq!(latest.get("passRate").and_then(Value::as_f64), Some(1.0));
    assert_eq!(latest.get("passedCount").and_then(Value::as_i64), Some(1));
    let results = latest
        .get("results")
        .and_then(Value::as_array)
        .ok_or("missing results")?;
    let first = results.first().ok_or("missing case result")?;
    assert_eq!(text_of(first, "result"), Some("passed"));
    assert_eq!(first.get("passes").and_then(Value::as_i64), Some(3));
    let trials = first
        .get("trials")
        .and_then(Value::as_array)
        .ok_or("missing trials")?;
    assert_eq!(trials.len(), 3);
    let verdicts = trials
        .first()
        .and_then(|trial| trial.get("criteria"))
        .and_then(Value::as_array)
        .ok_or("missing verdicts")?;
    assert_eq!(verdicts.len(), 2);
    assert_eq!(
        verdicts
            .first()
            .and_then(|v| v.get("met"))
            .and_then(Value::as_bool),
        Some(true)
    );

    let check = fx.publish_check(agent).await?;
    assert_eq!(check.get("satisfied").and_then(Value::as_bool), Some(true));
    assert_eq!(text_of(&check, "reason"), Some("ok"));

    // Usage: 3 agent calls + 3 judge calls, all purpose=eval against this agent.
    let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
    let eval_usage: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM usage_events WHERE purpose = 'eval' AND agent_id = $1",
    )
    .bind(agent)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(
        eval_usage >= 6,
        "expected agent+judge usage rows, got {eval_usage}"
    );

    assert_eq!(fx.publish(agent, rev).await?, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn concurrent_posts_and_consumers_race() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, _rev) = fx.make_agent("Race Agent").await?;
    fx.create_case(
        agent,
        json!({ "name": "Stub", "prompt": "hello", "expectedContains": ["stub"] }),
    )
    .await?;

    let path = format!("/v1/agents/{agent}/evals/run");
    let make_req = || -> TestResult<Request<Body>> {
        request_json(Method::POST, &path, &fx.owner_tok, json!({ "trials": 1 }))
    };
    let (first, second) = tokio::join!(
        fx.app.clone().oneshot(make_req()?),
        fx.app.clone().oneshot(make_req()?)
    );
    let first = first?;
    let second = second?;
    let mut statuses = vec![first.status(), second.status()];
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(
        statuses,
        vec![StatusCode::ACCEPTED, StatusCode::CONFLICT],
        "exactly one 202 and one 409"
    );
    let conflict_body = [first, second]
        .into_iter()
        .find(|res| res.status() == StatusCode::CONFLICT);
    if let Some(res) = conflict_body {
        let text = String::from_utf8(res.into_body().collect().await?.to_bytes().to_vec())?;
        assert!(text.contains("eval_run_active"), "409 body: {text}");
    }

    let (a, b) = tokio::join!(
        run_next_eval_job_in_tenant(&fx.state, Some(fx.tenant)),
        run_next_eval_job_in_tenant(&fx.state, Some(fx.tenant))
    );
    let processed = usize::from(a?) + usize::from(b?);
    assert_eq!(processed, 1, "exactly one consumer wins the job");

    let latest = fx.latest_run(agent).await?;
    assert_eq!(text_of(&latest, "status"), Some("passed"));
    assert_eq!(
        latest
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1),
        "results written exactly once"
    );
    Ok(())
}

#[tokio::test]
async fn tenancy_and_viewer_denied_with_owner_controls() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, _rev) = fx.make_agent("Guarded Agent").await?;
    let case = fx
        .create_case(
            agent,
            json!({ "name": "Check", "prompt": "hello", "expectedContains": ["stub"] }),
        )
        .await?;
    let case_id = id(&case)?;
    let (_other_tenant, _other_user, other_tok) = fx.second_tenant().await?;
    let viewer_tok = fx.viewer().await?;

    let cross = |method: Method, path: String, tok: &str, body: Option<Value>| {
        let app = fx.app.clone();
        let tok = tok.to_owned();
        async move {
            let req = match body {
                Some(value) => request_json(method, &path, &tok, value)?,
                None => request(method, &path, &tok)?,
            };
            Ok::<_, Box<dyn Error>>(app.oneshot(req).await?)
        }
    };

    // Cross-tenant: every operation is a 404.
    let list = cross(
        Method::GET,
        format!("/v1/agents/{agent}/evals"),
        &other_tok,
        None,
    )
    .await?;
    assert_eq!(list.status(), StatusCode::NOT_FOUND);
    let create = cross(
        Method::POST,
        format!("/v1/agents/{agent}/evals/cases"),
        &other_tok,
        Some(json!({ "name": "x", "prompt": "y", "expectedContains": ["z"] })),
    )
    .await?;
    assert_eq!(create.status(), StatusCode::NOT_FOUND);
    let patch = cross(
        Method::PATCH,
        format!("/v1/agents/{agent}/evals/cases/{case_id}"),
        &other_tok,
        Some(json!({ "name": "hacked" })),
    )
    .await?;
    assert_eq!(patch.status(), StatusCode::NOT_FOUND);
    let delete = cross(
        Method::DELETE,
        format!("/v1/agents/{agent}/evals/cases/{case_id}"),
        &other_tok,
        None,
    )
    .await?;
    assert_eq!(delete.status(), StatusCode::NOT_FOUND);
    let run = cross(
        Method::POST,
        format!("/v1/agents/{agent}/evals/run"),
        &other_tok,
        Some(json!({ "trials": 1 })),
    )
    .await?;
    assert_eq!(run.status(), StatusCode::NOT_FOUND);

    // Owner positive controls still work.
    let owner_run = fx.start_run(agent, Some(1)).await?;
    assert_eq!(owner_run.status(), StatusCode::ACCEPTED);
    let owner_body = String::from_utf8(owner_run.into_body().collect().await?.to_bytes().to_vec())?;
    let run_value: Value = serde_json::from_str(&owner_body)?;
    let run_id = id(&run_value)?;

    // Cross-tenant cancel is a 404; viewer writes are refused; owner cancel succeeds.
    let cancel_other = cross(
        Method::POST,
        format!("/v1/agents/{agent}/evals/runs/{run_id}/cancel"),
        &other_tok,
        None,
    )
    .await?;
    assert_eq!(cancel_other.status(), StatusCode::NOT_FOUND);

    let viewer_create = cross(
        Method::POST,
        format!("/v1/agents/{agent}/evals/cases"),
        &viewer_tok,
        Some(json!({ "name": "x", "prompt": "y", "expectedContains": ["z"] })),
    )
    .await?;
    assert_eq!(viewer_create.status(), StatusCode::NOT_FOUND);
    let viewer_patch = cross(
        Method::PATCH,
        format!("/v1/agents/{agent}/evals/cases/{case_id}"),
        &viewer_tok,
        Some(json!({ "name": "hacked" })),
    )
    .await?;
    assert_eq!(viewer_patch.status(), StatusCode::NOT_FOUND);
    let viewer_run = cross(
        Method::POST,
        format!("/v1/agents/{agent}/evals/run"),
        &viewer_tok,
        Some(json!({ "trials": 1 })),
    )
    .await?;
    assert_eq!(viewer_run.status(), StatusCode::NOT_FOUND);
    let viewer_cancel = cross(
        Method::POST,
        format!("/v1/agents/{agent}/evals/runs/{run_id}/cancel"),
        &viewer_tok,
        None,
    )
    .await?;
    assert_eq!(viewer_cancel.status(), StatusCode::NOT_FOUND);

    let owner_cancel = call(
        &fx.app,
        Method::POST,
        &format!("/v1/agents/{agent}/evals/runs/{run_id}/cancel"),
        &fx.owner_tok,
        None,
    )
    .await?;
    assert_eq!(owner_cancel.status(), StatusCode::OK);
    let cancelled_text = String::from_utf8(
        owner_cancel
            .into_body()
            .collect()
            .await?
            .to_bytes()
            .to_vec(),
    )?;
    let cancelled: Value = serde_json::from_str(&cancelled_text)?;
    assert_eq!(text_of(&cancelled, "status"), Some("cancelled"));

    // Drain the queued job so the fixture's queue is clean for later phases.
    assert!(fx.execute_one().await?);
    let latest = fx.latest_run(agent).await?;
    assert_eq!(text_of(&latest, "status"), Some("cancelled"));
    Ok(())
}

#[tokio::test]
async fn stale_runs_reconcile_and_unblock() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, _rev) = fx.make_agent("Stale Agent").await?;
    fx.create_case(
        agent,
        json!({ "name": "Check", "prompt": "hello", "expectedContains": ["stub"] }),
    )
    .await?;

    // Queued and older than 30 minutes -> error on read, and a new POST succeeds.
    let first = fx.start_run(agent, Some(1)).await?;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let first_text = String::from_utf8(first.into_body().collect().await?.to_bytes().to_vec())?;
    let first_run: Value = serde_json::from_str(&first_text)?;
    let first_id = id(&first_run)?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE agent_eval_runs SET created_at = now() - INTERVAL '31 minutes' WHERE id = $1",
        )
        .bind(first_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let stale = fx.latest_run(agent).await?;
    assert_eq!(text_of(&stale, "status"), Some("error"));
    assert_eq!(text_of(&stale, "errorCode"), Some("worker_interrupted"));
    let second = fx.start_run(agent, Some(1)).await?;
    assert_eq!(second.status(), StatusCode::ACCEPTED);
    assert!(fx.execute_one().await?);
    assert_eq!(
        text_of(&fx.latest_run(agent).await?, "status"),
        Some("passed")
    );

    // Running with a heartbeat older than 90 s -> error on read.
    let third = fx.start_run(agent, Some(1)).await?;
    assert_eq!(third.status(), StatusCode::ACCEPTED);
    let third_text = String::from_utf8(third.into_body().collect().await?.to_bytes().to_vec())?;
    let third_run: Value = serde_json::from_str(&third_text)?;
    let third_id = id(&third_run)?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE agent_eval_runs SET status = 'running', \
               heartbeat_at = now() - INTERVAL '91 seconds' WHERE id = $1",
        )
        .bind(third_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let evals = fx.get_evals(agent).await?;
    assert!(evals.get("activeRun").is_some_and(Value::is_null));
    assert_eq!(
        text_of(&fx.latest_run(agent).await?, "status"),
        Some("error")
    );
    assert_eq!(
        text_of(&fx.publish_check(agent).await?, "reason"),
        Some("latest_failed")
    );
    Ok(())
}

#[tokio::test]
async fn publish_check_matrix() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, rev) = fx.make_agent("Matrix Agent").await?;
    let case = fx
        .create_case(
            agent,
            json!({ "name": "Check", "prompt": "hello", "expectedContains": ["stub"] }),
        )
        .await?;
    let case_id = id(&case)?;

    // No finished run yet.
    assert_eq!(
        text_of(&fx.publish_check(agent).await?, "reason"),
        Some("no_run")
    );
    assert_eq!(fx.publish(agent, rev).await?, StatusCode::CONFLICT);

    // Passing run satisfies.
    assert_eq!(
        fx.start_run(agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    let ok = fx.publish_check(agent).await?;
    assert_eq!(ok.get("satisfied").and_then(Value::as_bool), Some(true));

    // Editing the case changes the suite -> no longer satisfied.
    json_expect(
        &fx.app,
        Method::PATCH,
        &format!("/v1/agents/{agent}/evals/cases/{case_id}"),
        &fx.owner_tok,
        Some(json!({ "expectedContains": ["stub", "answer"] })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        text_of(&fx.publish_check(agent).await?, "reason"),
        Some("suite_changed")
    );
    assert_eq!(fx.publish(agent, rev).await?, StatusCode::CONFLICT);

    // Fresh pass satisfies again; then a later failing run re-blocks.
    assert_eq!(
        fx.start_run(agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    assert_eq!(
        fx.publish_check(agent)
            .await?
            .get("satisfied")
            .and_then(Value::as_bool),
        Some(true)
    );
    let failing = fx
        .create_case(
            agent,
            json!({
                "name": "Impossible",
                "prompt": "hello",
                "expectedContains": ["text-that-never-appears"]
            }),
        )
        .await?;
    let failing_id = id(&failing)?;
    assert_eq!(
        fx.start_run(agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    assert_eq!(
        text_of(&fx.latest_run(agent).await?, "status"),
        Some("failed")
    );
    assert_eq!(
        text_of(&fx.publish_check(agent).await?, "reason"),
        Some("latest_failed")
    );
    assert_eq!(fx.publish(agent, rev).await?, StatusCode::CONFLICT);

    // Remove the failing case, pass, then save new draft edits: the pass is for an older
    // revision and publish is blocked again.
    let delete_res = call(
        &fx.app,
        Method::DELETE,
        &format!("/v1/agents/{agent}/evals/cases/{failing_id}"),
        &fx.owner_tok,
        None,
    )
    .await?;
    assert_eq!(delete_res.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        fx.start_run(agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    assert_eq!(
        fx.publish_check(agent)
            .await?
            .get("satisfied")
            .and_then(Value::as_bool),
        Some(true)
    );
    let edited = json_expect(
        &fx.app,
        Method::PATCH,
        &format!("/v1/agents/{agent}"),
        &fx.owner_tok,
        Some(json!({ "systemPrompt": "Edited after the passing run" })),
        StatusCode::OK,
    )
    .await?;
    let rev2 = edited
        .get("draftRevision")
        .and_then(Value::as_i64)
        .ok_or("missing draftRevision")?;
    let stale_check = fx.publish_check(agent).await?;
    assert_eq!(
        stale_check.get("satisfied").and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(text_of(&stale_check, "reason"), Some("unsaved"));
    assert_eq!(fx.publish(agent, rev2).await?, StatusCode::CONFLICT);

    // No cases at all: the check reports no_cases, but publishing itself is ungated.
    let (bare, bare_rev) = fx.make_agent("Bare Agent").await?;
    assert_eq!(
        text_of(&fx.publish_check(bare).await?, "reason"),
        Some("no_cases")
    );
    assert_eq!(fx.publish(bare, bare_rev).await?, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn judge_garbage_becomes_trial_error_not_pass() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, _rev) = fx.make_agent("Judge Garbage Agent").await?;
    fx.create_case(
        agent,
        json!({
            "name": "Rubric",
            "prompt": "Jam berapa buka?",
            "criteria": ["Answers in Indonesian", "Asks which branch first"]
        }),
    )
    .await?;

    for mode in [
        JudgeMode::Malformed,
        JudgeMode::MissingIndex,
        JudgeMode::DuplicateIndex,
        JudgeMode::OutOfRange,
        JudgeMode::NonBoolean,
    ] {
        fx.set_judge_mode(mode);
        assert_eq!(
            fx.start_run(agent, Some(1)).await?.status(),
            StatusCode::ACCEPTED
        );
        assert!(fx.execute_one().await?);
        let latest = fx.latest_run(agent).await?;
        assert_eq!(
            text_of(&latest, "status"),
            Some("error"),
            "mode {mode:?} must error the run"
        );
        let case_result = latest
            .get("results")
            .and_then(Value::as_array)
            .and_then(|rows| rows.first())
            .ok_or("missing case result")?;
        assert_eq!(
            text_of(case_result, "result"),
            Some("error"),
            "mode {mode:?}"
        );
        assert_eq!(case_result.get("errors").and_then(Value::as_i64), Some(1));
    }

    // A clean unmet verdict is a failure with the judge's reason, not an error.
    fx.set_judge_mode(JudgeMode::UnmetFirst);
    assert_eq!(
        fx.start_run(agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    let latest = fx.latest_run(agent).await?;
    assert_eq!(text_of(&latest, "status"), Some("failed"));
    let case_result = latest
        .get("results")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or("missing case result")?;
    assert_eq!(text_of(case_result, "result"), Some("failed"));
    let trial = case_result
        .get("trials")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or("missing trial")?;
    let reasons = trial
        .get("failureReasons")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str().unwrap_or_default().contains("Criterion 1")),
        "reasons: {reasons:?}"
    );

    // Deterministic failure skips the judge entirely.
    fx.set_judge_mode(JudgeMode::MetAll);
    let calls_before = fx.stub.judge_calls.load(Ordering::SeqCst);
    let (agent2, _rev2) = fx.make_agent("Skip Agent").await?;
    fx.create_case(
        agent2,
        json!({
            "name": "Deterministic fail",
            "prompt": "hello",
            "criteria": ["Anything"],
            "expectedContains": ["never-there"]
        }),
    )
    .await?;
    assert_eq!(
        fx.start_run(agent2, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    assert_eq!(
        text_of(&fx.latest_run(agent2).await?, "status"),
        Some("failed")
    );
    assert_eq!(
        fx.stub.judge_calls.load(Ordering::SeqCst),
        calls_before,
        "judge must not run after a deterministic failure"
    );
    Ok(())
}

#[tokio::test]
async fn validation_patch_semantics_and_legacy_rows() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, rev) = fx.make_agent("Validation Agent").await?;

    // No checks at all.
    fx.create_case_expect(
        agent,
        json!({ "name": "x", "prompt": "y" }),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    // Bad history shapes.
    for history in [
        json!([{ "role": "system", "content": "hi" }]),
        json!([{ "role": "developer", "content": "hi" }]),
        json!([{ "role": "user", "content": "bad\u{0}content" }]),
        json!([{ "role": "user", "content": "   " }]),
    ] {
        fx.create_case_expect(
            agent,
            json!({
                "name": "x", "prompt": "y",
                "history": history,
                "expectedContains": ["stub"]
            }),
            StatusCode::BAD_REQUEST,
        )
        .await?;
    }
    let eleven_turns: Vec<Value> = (0..11)
        .map(|_| json!({ "role": "user", "content": "x" }))
        .collect();
    fx.create_case_expect(
        agent,
        json!({
            "name": "x", "prompt": "y",
            "history": eleven_turns,
            "expectedContains": ["stub"]
        }),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    // Over-limit criteria and bogus source.
    let eleven_criteria: Vec<String> = (0..11).map(|i| format!("c{i}")).collect();
    fx.create_case_expect(
        agent,
        json!({ "name": "x", "prompt": "y", "criteria": eleven_criteria }),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    fx.create_case_expect(
        agent,
        json!({
            "name": "x", "prompt": "y",
            "criteria": ["x".repeat(301)]
        }),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    fx.create_case_expect(
        agent,
        json!({
            "name": "x", "prompt": "y",
            "source": "bogus",
            "expectedContains": ["stub"]
        }),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    // Invalid trials value.
    let bad_trials = fx.start_run(agent, Some(2)).await?;
    assert_eq!(bad_trials.status(), StatusCode::BAD_REQUEST);

    // A valid case, then PATCH semantics.
    let case = fx
        .create_case(
            agent,
            json!({
                "name": "Patchable",
                "prompt": "hello",
                "criteria": ["Answers"],
                "referenceAnswer": "stub answer",
                "expectedContains": ["stub"]
            }),
        )
        .await?;
    let case_id = id(&case)?;
    let patch = |body: Value| {
        let app = fx.app.clone();
        let tok = fx.owner_tok.clone();
        async move {
            call(
                &app,
                Method::PATCH,
                &format!("/v1/agents/{agent}/evals/cases/{case_id}"),
                &tok,
                Some(body),
            )
            .await
        }
    };
    // name/prompt cannot be cleared.
    assert_eq!(
        patch(json!({ "name": null })).await?.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        patch(json!({ "prompt": null })).await?.status(),
        StatusCode::BAD_REQUEST
    );
    // Clearing every check is rejected.
    assert_eq!(
        patch(json!({
            "criteria": null,
            "expectedContains": null,
            "forbiddenContains": null,
            "expectedTools": null
        }))
        .await?
        .status(),
        StatusCode::BAD_REQUEST
    );
    // Clearing the optional reference works; absent fields keep their values.
    let cleared = patch(json!({ "referenceAnswer": null })).await?;
    assert_eq!(cleared.status(), StatusCode::OK);
    let cleared_text = String::from_utf8(cleared.into_body().collect().await?.to_bytes().to_vec())?;
    let cleared_value: Value = serde_json::from_str(&cleared_text)?;
    assert!(
        cleared_value
            .get("referenceAnswer")
            .is_some_and(Value::is_null)
    );
    assert_eq!(text_of(&cleared_value, "name"), Some("Patchable"));
    let renamed = patch(json!({ "name": "Renamed", "criteria": ["Baru"] })).await?;
    assert_eq!(renamed.status(), StatusCode::OK);
    let renamed_text = String::from_utf8(renamed.into_body().collect().await?.to_bytes().to_vec())?;
    let renamed_value: Value = serde_json::from_str(&renamed_text)?;
    assert_eq!(text_of(&renamed_value, "name"), Some("Renamed"));
    assert_eq!(
        renamed_value
            .get("criteria")
            .and_then(Value::as_array)
            .map(|a| a.first().and_then(Value::as_str)),
        Some(Some("Baru"))
    );

    // Legacy: a pre-v2 case with no checks still runs, and a v1 results row lists as one trial.
    let (legacy_agent, legacy_rev) = fx.make_agent("Legacy Agent").await?;
    let legacy_case_id = Uuid::now_v7();
    let v1_run_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO agent_eval_cases (id, tenant_id, agent_id, name, prompt, created_by) \
             VALUES ($1, $2, $3, 'Legacy', 'Say hello', $4)",
        )
        .bind(legacy_case_id)
        .bind(fx.tenant.as_uuid())
        .bind(legacy_agent)
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO agent_eval_runs \
               (id, tenant_id, agent_id, run_by, draft_revision, status, total_cases, \
                passed_cases, results_json) \
             VALUES ($1, $2, $3, $4, $5, 'passed', 1, 1, $6)",
        )
        .bind(v1_run_id)
        .bind(fx.tenant.as_uuid())
        .bind(legacy_agent)
        .bind(fx.owner.as_uuid())
        .bind(i32::try_from(legacy_rev).unwrap_or(1))
        .bind(json!([{
            "caseId": legacy_case_id,
            "name": "Legacy",
            "passed": true,
            "failureReasons": [],
            "toolsCalled": [],
            "replyPreview": "stub answer",
            "elapsedMs": 5
        }]))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let evals = fx.get_evals(legacy_agent).await?;
    let v1 = evals
        .get("recentRuns")
        .and_then(Value::as_array)
        .and_then(|runs| {
            runs.iter().find(|run| {
                run.get("id").and_then(Value::as_str) == Some(v1_run_id.to_string().as_str())
            })
        })
        .ok_or("v1 run missing from list")?;
    let v1_first = v1
        .get("results")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .ok_or("v1 result missing")?;
    assert_eq!(text_of(v1_first, "result"), Some("passed"));
    assert_eq!(
        v1_first
            .get("trials")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(1)
    );

    assert_eq!(
        fx.start_run(legacy_agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    assert_eq!(
        text_of(&fx.latest_run(legacy_agent).await?, "status"),
        Some("passed")
    );
    let _ = rev;
    Ok(())
}

#[tokio::test]
async fn membership_revoked_and_empty_suite_at_execution() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, _rev) = fx.make_agent("Revoke Agent").await?;
    fx.create_case(
        agent,
        json!({ "name": "Check", "prompt": "hello", "expectedContains": ["stub"] }),
    )
    .await?;
    assert_eq!(
        fx.start_run(agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    // Membership is suspended between enqueue and execution.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        let suspended = sqlx::query(
            "UPDATE tenant_memberships SET status = 'suspended'              WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        assert_eq!(
            suspended.rows_affected(),
            1,
            "membership row must be suspended"
        );
        tx.commit().await?;
    }
    assert!(
        fx.execute_one().await?,
        "job is claimed and finished as an access error"
    );
    // While suspended, session auth refuses the owner (401), so read the finished run
    // straight from the tenant transaction the job itself would have used.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        let (status, error_code): (String, Option<String>) = sqlx::query_as(
            "SELECT status, error_code FROM agent_eval_runs WHERE agent_id = $1 \
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(agent)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(status, "error");
        assert_eq!(error_code.as_deref(), Some("access_changed"));
    }
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE tenant_memberships SET status = 'active'              WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Deleting the last case before execution ends the run as no_cases.
    let (agent2, _rev2) = fx.make_agent("Empty Agent").await?;
    let case2 = fx
        .create_case(
            agent2,
            json!({ "name": "Check", "prompt": "hello", "expectedContains": ["stub"] }),
        )
        .await?;
    let case2_id = id(&case2)?;
    assert_eq!(
        fx.start_run(agent2, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    let delete_res = call(
        &fx.app,
        Method::DELETE,
        &format!("/v1/agents/{agent2}/evals/cases/{case2_id}"),
        &fx.owner_tok,
        None,
    )
    .await?;
    assert_eq!(delete_res.status(), StatusCode::NO_CONTENT);
    assert!(fx.execute_one().await?);
    let latest2 = fx.latest_run(agent2).await?;
    assert_eq!(text_of(&latest2, "status"), Some("error"));
    assert_eq!(text_of(&latest2, "errorCode"), Some("no_cases"));
    Ok(())
}

#[tokio::test]
async fn forged_payload_naming_other_tenant_run_is_ignored() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    let (agent, _rev) = fx.make_agent("Payload Agent").await?;
    fx.create_case(
        agent,
        json!({ "name": "Check", "prompt": "hello", "expectedContains": ["stub"] }),
    )
    .await?;
    let started = fx.start_run(agent, Some(1)).await?;
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    let started_text = String::from_utf8(started.into_body().collect().await?.to_bytes().to_vec())?;
    let run_value: Value = serde_json::from_str(&started_text)?;
    let run_id = id(&run_value)?;
    assert!(fx.execute_one().await?);
    assert_eq!(
        text_of(&fx.latest_run(agent).await?, "status"),
        Some("passed")
    );

    // A job inserted into another tenant naming this run must not touch it.
    let (other_tenant, other_user, _tok) = fx.second_tenant().await?;
    let forged_job = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs (id, tenant_id, principal_id, kind, payload) VALUES ($1, $2, $3, 'agent_eval_run', $4)",
    )
    .bind(forged_job)
    .bind(other_tenant.as_uuid())
    .bind(other_user.as_uuid())
    .bind(json!({ "runId": run_id, "agentId": agent }))
    .execute(fx.migrator.raw_pool())
    .await?;
    assert!(
        run_next_eval_job_in_tenant(&fx.state, Some(other_tenant)).await?,
        "forged job should be claimed under its own tenant"
    );
    assert_eq!(
        text_of(&fx.latest_run(agent).await?, "status"),
        Some("passed")
    );
    let forged_status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
        .bind(forged_job)
        .fetch_one(fx.migrator.raw_pool())
        .await?;
    assert_eq!(forged_status, "succeeded");
    Ok(())
}

#[tokio::test]
async fn judge_unavailable_in_echo_mode_errors_rubric_trials() -> TestResult {
    let Some(fx) = Fixture::new(false).await? else {
        return Ok(());
    };
    let (agent, _rev) = fx.make_agent("Echo Agent").await?;
    fx.create_case(
        agent,
        json!({
            "name": "Rubric",
            "prompt": "Jam berapa buka?",
            "criteria": ["Answers in Indonesian"]
        }),
    )
    .await?;
    assert_eq!(
        fx.start_run(agent, Some(1)).await?.status(),
        StatusCode::ACCEPTED
    );
    assert!(fx.execute_one().await?);
    let latest = fx.latest_run(agent).await?;
    assert_eq!(text_of(&latest, "status"), Some("error"));
    let trial = latest
        .get("results")
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .and_then(|case| case.get("trials"))
        .and_then(Value::as_array)
        .and_then(|rows| rows.first())
        .cloned()
        .ok_or("missing trial")?;
    let reasons = trial
        .get("failureReasons")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        reasons
            .iter()
            .any(|r| r.as_str() == Some("judge_unavailable")),
        "reasons: {reasons:?}"
    );
    Ok(())
}
