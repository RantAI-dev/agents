//! Every read of Knowledge content is authorized at the moment it is returned.
//!
//! | area | file |
//! |---|---|
//! | citations in history, replayed runs and pipeline runs | `citations` |
//! | a turn that is still running when access goes away, and what upstream refuses | `turns` |
//! | receipts, documents, jobs, connectors, projects, diagnostics, downloads | `routes` |
//! | deletes, reindexes and syncs that reach `rantai-kb`, or do not | `sync` |
//! | the old and the new copy while a document is replaced, and runs that end twice | `replacement` |
//! | which failed document the next push of a feed replaces, and two pushes at once | `feeds` |
//! | what the service's own diagnostics and the deletion queue tell whom | `diagnostics` |
//! | a turn that waits for its files, and the sweep that may take them | `files` |
//! | what a pipeline made of passages, and the numbers it cites by | `pipelines` |
//! | a pipeline step that is on its way while access or the run changes | `steps_on_their_way` |
//! | the file a document was made from | `original_file` |
//! | a key or a setting of the service that is wrong, and who is told what | `service_key` |
//! | which part of a stored document is read, and the numbers of its citations | `local_reading` |
//!
//! Every refusal stands next to the person who may read, so a route that is simply broken fails here
//! too.
use crate::common::*;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agents_db::DbPool;
use agents_db::rbac::{OrgUnitStore, RbacStore};
use agents_kb::RantaiKbService;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use uuid::Uuid;

mod citations;
mod diagnostics;
mod feeds;
mod files;
mod local_reading;
mod original_file;
mod pipelines;
mod replacement;
mod routes;
mod service_key;
mod steps_on_their_way;
mod sync;
mod turns;

const LONG: Duration = Duration::from_secs(20);

struct Person {
    id: UserId,
    email: String,
    token: String,
}

impl Person {
    fn principal(&self) -> String {
        format!("user:{}", self.id)
    }
}

struct Fx {
    app: Router,
    state: AppState,
    pool: DbPool,
    tenant: TenantId,
    /// Admin of the workspace and owner of every knowledge base here.
    owner: Person,
    /// A plain member: sees only what is shared with them.
    member: Person,
}

#[derive(Default)]
struct Backends<'a> {
    model: Option<&'a Model>,
    upstream: Option<&'a Upstream>,
}

impl Fx {
    /// Documents live in our own database, and no model is configured: an answer is an echo of the
    /// question that cites what the search before it found.
    async fn local() -> TestResult<Option<Self>> {
        Self::with(Backends::default()).await
    }

    async fn with(backends: Backends<'_>) -> TestResult<Option<Self>> {
        let Some((migrator_url, app_url)) = require_pg() else {
            return Ok(None);
        };
        let migrator = DbPool::connect(&migrator_url, 2).await?;
        migrator.migrate().await?;
        let pool = DbPool::connect(&app_url, 8).await?;
        let tenant = new_tenant(&migrator, "kb-access").await?;
        let mut people = Vec::new();
        for (label, role) in [("owner", "admin"), ("member", "member")] {
            let user = new_user(&migrator, label).await?;
            add_membership(&pool, tenant, user, role).await?;
            if role == "admin" {
                grant_admin(&pool, tenant, user).await?;
            }
            people.push(Person {
                id: user,
                email: format!("{label}-{user}@example.test"),
                token: token(&pool, tenant, user).await?,
            });
        }
        let member = people.pop().ok_or("no member")?;
        let owner = people.pop().ok_or("no owner")?;
        let rantai_kb = backends
            .upstream
            .map(|upstream| RantaiKbService::with_pinned_origin(&upstream.origin, "rkb_secret"))
            .transpose()?
            .map(Arc::new);
        let state = AppState {
            db: Some(pool.clone()),
            rantai_kb,
            llm_base_url: backends.model.map(|model| Arc::from(model.url.as_str())),
            llm_api_key: backends.model.map(|_| Arc::from("stub-key")),
            llm_default_model: Arc::from("stub-model"),
            ..AppState::default()
        };
        let (app, _) = build_router_and_openapi(state.clone());
        Ok(Some(Self {
            app,
            state,
            pool,
            tenant,
            owner,
            member,
        }))
    }

    async fn ok(
        &self,
        who: &Person,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> TestResult<Value> {
        let res = call(&self.app, method.clone(), path, &who.token, body).await?;
        let status = res.status();
        let text = body_text(res).await?;
        assert!(status.is_success(), "{method} {path}: {status} {text}");
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn get(&self, who: &Person, path: &str) -> TestResult<Value> {
        self.ok(who, Method::GET, path, None).await
    }

    /// The call is refused, in the words used for something that does not exist: `missing` is the
    /// same path with an id nobody has.
    async fn hidden(
        &self,
        who: &Person,
        method: Method,
        path: &str,
        missing: &str,
        body: Option<Value>,
    ) -> TestResult {
        let mut answers = Vec::new();
        for path in [path, missing] {
            let res = call(&self.app, method.clone(), path, &who.token, body.clone()).await?;
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{method} {path}");
            let mut answer: Value = body_json(res).await?;
            answer
                .pointer_mut("/error")
                .and_then(Value::as_object_mut)
                .ok_or("no error")?
                .remove("requestId");
            answers.push(answer);
        }
        assert_eq!(answers.first(), answers.last(), "{method} {path}");
        Ok(())
    }

    async fn kb(&self, name: &str) -> TestResult<Uuid> {
        let body = json!({ "name": name, "description": format!("About {name}") });
        id(&self
            .ok(&self.owner, Method::POST, "/v1/kb", Some(body))
            .await?)
    }

    /// A document only `acl` may read; everyone who sees the base, when it is empty.
    async fn doc(&self, kb: Uuid, title: &str, text: &str, acl: &[String]) -> TestResult<Value> {
        self.ok(
            &self.owner,
            Method::POST,
            &format!("/v1/kb/{kb}/upload"),
            Some(json!({
                "filename": format!("{title}.txt"),
                "dataBase64": BASE64.encode(text),
                "title": title,
                "aclPrincipals": acl,
            })),
        )
        .await
    }

    async fn share(&self, kb: Uuid, who: &Person, level: &str) -> TestResult {
        let body = json!({ "principalKind": "user", "email": who.email, "accessLevel": level });
        let path = format!("/v1/kb/{kb}/grants");
        self.ok(&self.owner, Method::POST, &path, Some(body))
            .await?;
        Ok(())
    }

    async fn unshare(&self, kb: Uuid, who: &Person) -> TestResult {
        let path = format!("/v1/kb/{kb}/grants/{}", who.id);
        self.ok(&self.owner, Method::DELETE, &path, None).await?;
        Ok(())
    }

    /// Lets the member build agents and pipelines. Which bases they see is still up to the grants.
    async fn make_member_a_builder(&self) -> TestResult {
        let permissions = [
            "kb.view",
            "agent.view",
            "agent.edit",
            "pipeline.view",
            "pipeline.run",
        ]
        .map(str::to_owned);
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let role = RbacStore::create_role(&mut tx, "builder", "Builder", &permissions).await?;
        RbacStore::assign_role(&mut tx, self.member.id, role, None).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn unit(&self) -> TestResult<Uuid> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let unit = OrgUnitStore::create_org_unit(&mut tx, None, "Legal").await?;
        tx.commit().await?;
        Ok(unit)
    }

    async fn join(&self, unit: Uuid, who: &Person) -> TestResult {
        self.membership(
            "INSERT INTO org_unit_members (tenant_id, org_unit_id, user_id) VALUES ($1, $2, $3)",
            unit,
            who,
        )
        .await
    }

    async fn leave(&self, unit: Uuid, who: &Person) -> TestResult {
        self.membership(
            "DELETE FROM org_unit_members \
             WHERE tenant_id = $1 AND org_unit_id = $2 AND user_id = $3",
            unit,
            who,
        )
        .await
    }

    async fn membership(&self, sql: &str, unit: Uuid, who: &Person) -> TestResult {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant, Some(self.owner.id))
            .await?;
        let done = sqlx::query(sql)
            .bind(self.tenant.as_uuid())
            .bind(unit)
            .bind(who.id.as_uuid())
            .execute(tx.conn())
            .await?;
        assert_eq!(done.rows_affected(), 1);
        tx.commit().await?;
        Ok(())
    }

    async fn chat(&self, who: &Person, body: Value) -> TestResult<Uuid> {
        id(&self.ok(who, Method::POST, "/v1/chats", Some(body)).await?)
    }

    /// Asks in `chat` and returns the whole stream.
    async fn ask(&self, who: &Person, chat: Uuid, body: Value) -> TestResult<String> {
        let path = format!("/v1/chats/{chat}/messages");
        let res = call(&self.app, Method::POST, &path, &who.token, Some(body)).await?;
        let status = res.status();
        let text = tokio::time::timeout(LONG, body_text(res)).await??;
        assert_eq!(status, StatusCode::OK, "{text}");
        Ok(text)
    }
}

fn text_at<'a>(value: &'a Value, pointer: &str) -> TestResult<&'a str> {
    at(value, pointer)?
        .as_str()
        .ok_or_else(|| format!("{pointer} is not a string in {value}").into())
}

/// A stub `rantai-kb` that notes every call.
struct Upstream {
    origin: String,
    shared: Arc<Mutex<UpstreamState>>,
    asked: Arc<Semaphore>,
    go: Arc<Semaphore>,
}

type RawAnswer = fn() -> Response;

#[derive(Default)]
struct UpstreamState {
    calls: Vec<String>,
    documents: usize,
    /// What reading and searching answer with, when not 200.
    refuse: Option<u16>,
    /// Calls that start with one of these fail with the code.
    fail: Vec<(String, u16)>,
    /// Calls that start with this wait for [`Upstream::release`].
    hold: Option<String>,
    /// What was uploaded, as it came over the wire.
    uploads: Vec<String>,
    /// What each search asked for.
    searches: Vec<Value>,
    search: Value,
    /// What the next search answers with, once.
    first_search: Option<Value>,
    /// `(status, error)` by job id; a job without an entry has succeeded.
    jobs: BTreeMap<String, (String, Option<String>)>,
    /// What reading a document reports besides its text.
    degrades: Option<Value>,
    /// Who the last call was made for.
    principals: String,
    /// The answer to `GET /v1/documents/{id}/raw`.
    raw: Option<RawAnswer>,
    /// What these calls answer instead, by `METHOD path`.
    answers: BTreeMap<String, Value>,
}

impl Upstream {
    async fn spawn() -> TestResult<Self> {
        let shared = Arc::new(Mutex::new(UpstreamState::default()));
        let (asked, go) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let (state, told, wait) = (Arc::clone(&shared), Arc::clone(&asked), Arc::clone(&go));
        let router = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let (state, told, wait) =
                    (Arc::clone(&state), Arc::clone(&told), Arc::clone(&wait));
                async move {
                    if let (Ok(mut state), Some(who)) =
                        (state.lock(), headers.get("x-kb-principals"))
                    {
                        state.principals = who.to_str().unwrap_or_default().to_owned();
                    }
                    let answer = upstream_answer(&state, &method, uri.path(), &body);
                    let call = format!("{method} {}", uri.path());
                    let held = state.lock().is_ok_and(|s| {
                        s.hold.as_ref().is_some_and(|start| call.starts_with(start))
                    });
                    if held {
                        told.add_permits(1);
                        if let Ok(permit) = wait.acquire().await {
                            permit.forget();
                        }
                    }
                    // Long enough for calls that run at the same time to overlap.
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    answer
                }
            },
        );
        Ok(Self {
            origin: serve(router).await?,
            shared,
            asked,
            go,
        })
    }

    /// Resolves once `count` calls wait.
    async fn held(&self, count: u32) -> TestResult {
        tokio::time::timeout(LONG, self.asked.acquire_many(count))
            .await??
            .forget();
        Ok(())
    }

    /// Lets `count` waiting calls go, and holds no more.
    fn release(&self, count: usize) -> TestResult {
        self.set(|state| state.hold = None)?;
        self.go.add_permits(count);
        Ok(())
    }

    fn set(&self, change: impl FnOnce(&mut UpstreamState)) -> TestResult {
        change(&mut *self.shared.lock().map_err(|_| "poisoned")?);
        Ok(())
    }

    fn job(&self, id: &str, status: &str, error: Option<&str>) -> TestResult {
        let answer = (status.to_owned(), error.map(str::to_owned));
        self.set(|state| {
            state.jobs.insert(id.to_owned(), answer);
        })
    }

    /// The calls since the last time this was asked.
    fn calls(&self) -> TestResult<Vec<String>> {
        let mut state = self.shared.lock().map_err(|_| "poisoned")?;
        Ok(std::mem::take(&mut state.calls))
    }
}

fn upstream_answer(
    state: &Mutex<UpstreamState>,
    method: &Method,
    path: &str,
    body: &[u8],
) -> Response {
    let Ok(mut state) = state.lock() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let call = format!("{method} {path}");
    state.calls.push(call.clone());
    let sent = String::from_utf8_lossy(body).into_owned();
    let failure = state
        .fail
        .iter()
        .find(|(start, _)| call.starts_with(start.as_str()))
        .and_then(|(_, code)| StatusCode::from_u16(*code).ok());
    if let Some(status) = failure {
        return status.into_response();
    }
    if let Some(answer) = state.answers.get(&call) {
        return axum::Json(answer.clone()).into_response();
    }
    if let Some(raw) = state.raw.filter(|_| path.ends_with("/raw")) {
        return raw();
    }
    let segments: Vec<&str> = path.trim_matches('/').split('/').skip(1).collect();
    let reads = matches!(
        segments.as_slice(),
        ["search"] | ["documents", _, "structure" | "content"]
    );
    if reads
        && let Some(status) = state
            .refuse
            .and_then(|code| StatusCode::from_u16(code).ok())
    {
        return (status, axum::Json(json!({ "detail": "no" }))).into_response();
    }
    let body = match segments.as_slice() {
        ["health"] => json!({ "ok": true, "version": "1.1.0", "tier": "studio" }),
        ["documents"] if method == Method::GET => json!({ "documents": [] }),
        ["knowledge-bases"] => json!({ "knowledgeBase": {
            "id": format!("rkb_col_{}", Uuid::now_v7().simple()), "name": "kb", "description": ""
        } }),
        ["documents"] => {
            state.documents += 1;
            state.uploads.push(sent);
            let number = state.documents;
            json!({
                "id": format!("rkb_doc_{number}"), "jobId": format!("rkb_job_{number}"),
                "status": "queued", "title": "doc", "knowledgeBaseIds": []
            })
        }
        ["search"] => {
            state
                .searches
                .push(serde_json::from_str(&sent).unwrap_or_default());
            let first = state.first_search.take();
            first.unwrap_or_else(|| state.search.clone())
        }
        ["documents", doc, "structure"] => json!({
            "documentId": doc, "title": "t", "outlineVersion": 2, "sections": [], "figures": [],
            "pages": [], "estimatedChars": 1, "truncated": false
        }),
        ["documents", doc, "content"] => json!({
            "documentId": doc, "text": "upstream text", "range": {}, "truncated": false,
            "nextCursor": null, "refs": [],
            "degrades": state.degrades.clone().unwrap_or_else(|| json!([]))
        }),
        ["tables"] => json!({ "tables": [] }),
        ["jobs", job] => {
            let (status, error) = state
                .jobs
                .get(*job)
                .cloned()
                .unwrap_or_else(|| ("succeeded".to_owned(), None));
            json!({
                "id": job, "documentId": job.replace("job", "doc"), "status": status,
                "step": "done", "progress": 1.0, "error": error
            })
        }
        ["jobs", _, "retry"] => json!({ "jobId": "rkb_job_again" }),
        _ => json!({}),
    };
    axum::Json(body).into_response()
}

/// A stub model that answers from a script and can be held back before any of its steps.
struct Model {
    url: String,
    shared: Arc<Mutex<ModelState>>,
    asked: Arc<Semaphore>,
    go: Arc<Semaphore>,
}

#[derive(Default)]
struct ModelState {
    script: VecDeque<String>,
    requests: Vec<Value>,
    /// The requests that wait for [`Model::release`], counted from one.
    hold: Vec<usize>,
}

impl Model {
    async fn spawn() -> TestResult<Self> {
        let shared = Arc::new(Mutex::new(ModelState::default()));
        let (asked, go) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
        let (state, told, wait) = (Arc::clone(&shared), Arc::clone(&asked), Arc::clone(&go));
        let router = Router::new().route(
            "/v1/chat/completions",
            post(move |axum::Json(payload): axum::Json<Value>| {
                let (state, told, wait) =
                    (Arc::clone(&state), Arc::clone(&told), Arc::clone(&wait));
                async move {
                    // The turn's own routing call; not a step of the script.
                    if payload.get("response_format").is_some() {
                        let verdict = json!({
                            "standaloneQuery": "",
                            "route": { "candidates": [], "switch": false },
                            "policy": { "verdict": "allow", "categories": [], "confidence": 0.9 }
                        });
                        return sse(says(&verdict.to_string()));
                    }
                    let (answer, held) = {
                        let Ok(mut state) = state.lock() else {
                            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                        };
                        state.requests.push(payload);
                        let held = state.hold.contains(&state.requests.len());
                        (state.script.pop_front(), held)
                    };
                    if held {
                        told.add_permits(1);
                        if let Ok(permit) = wait.acquire().await {
                            permit.forget();
                        }
                    }
                    sse(answer.unwrap_or_else(|| says("Done.")))
                }
            }),
        );
        Ok(Self {
            url: format!("{}/v1", serve(router).await?),
            shared,
            asked,
            go,
        })
    }

    /// Plays `script` from now on, and waits before its answers to the requests `hold`.
    fn play(&self, script: Vec<String>, hold: &[usize]) -> TestResult {
        let mut state = self.shared.lock().map_err(|_| "poisoned")?;
        *state = ModelState {
            script: script.into(),
            requests: Vec::new(),
            hold: hold.to_vec(),
        };
        Ok(())
    }

    /// Resolves once every held request has arrived.
    async fn held(&self) -> TestResult {
        let count = u32::try_from(self.held_count()?)?;
        tokio::time::timeout(LONG, self.asked.acquire_many(count))
            .await??
            .forget();
        Ok(())
    }

    fn release(&self) -> TestResult {
        self.go.add_permits(self.held_count()?);
        Ok(())
    }

    fn held_count(&self) -> TestResult<usize> {
        Ok(self.shared.lock().map_err(|_| "poisoned")?.hold.len())
    }

    fn requests(&self) -> TestResult<Vec<Value>> {
        Ok(self.shared.lock().map_err(|_| "poisoned")?.requests.clone())
    }

    /// What the tool call `call_id` gave the model.
    fn tool_result(&self, call_id: &str) -> TestResult<String> {
        let requests = self.requests()?;
        let messages = arr(requests.last().ok_or("no request")?, "messages")?;
        messages
            .iter()
            .find(|message| message.get("tool_call_id").and_then(Value::as_str) == Some(call_id))
            .and_then(|message| message.get("content").and_then(Value::as_str))
            .map(str::to_owned)
            .ok_or_else(|| format!("no result of {call_id} in {messages:?}").into())
    }
}

fn sse(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/event-stream")], body).into_response()
}

fn says(text: &str) -> String {
    let chunk = json!({ "choices": [{ "delta": { "content": text } }] });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

fn calls(id: &str, name: &str, args: &Value) -> String {
    let chunk = json!({ "choices": [{ "delta": { "tool_calls": [{
        "index": 0, "id": id, "type": "function",
        "function": { "name": name, "arguments": args.to_string() }
    }] } }] });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
}

async fn serve(router: Router) -> TestResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(format!("http://{addr}"))
}
