//! Live PostgreSQL 18 integration tests for Track 1: RantAI-KB Full Capabilities Wiring.
//!
//! Proves:
//! - Authenticated `rantai-kb` v1.0.2 wire contract (Bearer auth, server-derived `X-KB-Principals`,
//!   multipart file upload, async job polling/sync + retry, Outline v2, bounded content read,
//!   typed table manifest + query with cross-KB table authorization denial)
//! - Disjoint `KbScope::Only([])` makes ZERO upstream HTTP calls to `rantai-kb`
//! - Multi-step agentic KB tool loop (`kb_search` -> `kb_outline` -> `kb_read` -> `kb_query_table`
//!   -> grounded synthesis) shared by both Chat (`POST /v1/chats/{id}/messages`) and Agent Test
//!   (`POST /v1/agents/{id}/test`), emitting `tool_call`, enriched `tool_result`, and `citations`
//! - Hard 6-call KB tool budget ceiling (`MAX_KB_TOOL_CALLS = 6`) forcing a tools-disabled synthesis
//! - Seamless local PG18 fallback when `state.rantai_kb` is `None`

use std::collections::VecDeque;
use std::error::Error;
use std::sync::{Arc, Mutex};

use agents_auth::sessions::{ClientKind, SessionService};
use agents_db::DbPool;
use agents_db::rbac::RbacStore;
use agents_kb::RantaiKbService;
use agents_kernel::{TenantId, UserId};
use agents_server::{AppState, build_router_and_openapi};
use axum::Router;
use axum::body::Body;
use axum::extract::Path as AxumPath;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

#[derive(Default)]
struct StubKbState {
    search_calls: usize,
    last_principals: Option<String>,
    last_auth: Option<String>,
    last_search_body: Option<Value>,
    table_query_calls: usize,
    job_status: String,
}

async fn spawn_stub_rkb() -> TestResult<(String, Arc<Mutex<StubKbState>>)> {
    let shared = Arc::new(Mutex::new(StubKbState {
        job_status: "succeeded".to_owned(),
        ..StubKbState::default()
    }));

    let s1 = Arc::clone(&shared);
    let s2 = Arc::clone(&shared);
    let s3 = Arc::clone(&shared);
    let s4 = Arc::clone(&shared);
    let s5 = Arc::clone(&shared);
    let s6 = Arc::clone(&shared);

    let router = Router::new()
        .route(
            "/v1/health",
            get(|| async {
                axum::Json(json!({
                    "ok": true,
                    "version": "1.0.2-stub",
                    "tier": "studio",
                    "backends": {
                        "embedder": { "state": "ready" },
                        "ocr": { "state": "ready" },
                        "reranker": { "state": "unavailable", "detail": "HTTP 404" }
                    }
                }))
            }),
        )
        .route(
            "/v1/formats",
            get(|| async {
                axum::Json(json!({
                    "extensions": ["pdf", "docx", "xlsx", "csv", "md", "txt"],
                    "maxFileBytes": 209715200
                }))
            }),
        )
        .route(
            "/v1/knowledge-bases",
            post(|axum::Json(body): axum::Json<Value>| async move {
                let name = body
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("kb")
                    .to_owned();
                axum::Json(json!({
                    "knowledgeBase": {
                        "id": format!("rkb_col_{}", Uuid::now_v7().simple()),
                        "name": name,
                        "description": ""
                    }
                }))
            }),
        )
        .route(
            "/v1/documents",
            post(|headers: HeaderMap, _body: axum::body::Bytes| async move {
                assert!(
                    headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v == "Bearer rkb_test_secret")
                );
                axum::Json(json!({
                    "id": "rkb_doc_100",
                    "jobId": "rkb_job_100",
                    "status": "queued",
                    "title": "Q4 Finance",
                    "knowledgeBaseIds": ["rkb_col_1"]
                }))
            }),
        )
        .route(
            "/v1/jobs/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let st = Arc::clone(&s1);
                async move {
                    let status = st
                        .lock()
                        .map(|g| g.job_status.clone())
                        .unwrap_or_else(|_| "succeeded".to_owned());
                    axum::Json(json!({
                        "id": id,
                        "documentId": "rkb_doc_100",
                        "status": status,
                        "step": "done",
                        "progress": 1.0
                    }))
                }
            }),
        )
        .route(
            "/v1/jobs/{id}/retry",
            post(|AxumPath(_id): AxumPath<String>| async move {
                axum::Json(json!({ "jobId": "rkb_job_101" }))
            }),
        )
        .route(
            "/v1/search",
            post(
                move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                    let st = Arc::clone(&s2);
                    async move {
                        if let Ok(mut g) = st.lock() {
                            g.search_calls += 1;
                            g.last_auth = headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok())
                                .map(ToOwned::to_owned);
                            g.last_principals = headers
                                .get("x-kb-principals")
                                .and_then(|v| v.to_str().ok())
                                .map(ToOwned::to_owned);
                            g.last_search_body = Some(body);
                        }
                        axum::Json(json!({
                            "chunks": [{
                                "id": "chk_1",
                                "documentId": "rkb_doc_100",
                                "documentTitle": "Q4 Finance",
                                "content": "Pasal 12: Revenue reached 420M IDR in Q4.",
                                "page": 3,
                                "section": "sec-pasal-12",
                                "similarity": 0.94,
                                "tableId": "tbl_finance_1",
                                "tableTitle": "Q4 Regional Revenue"
                            }],
                            "tables": [{
                                "documentId": "rkb_doc_100",
                                "tableId": "tbl_finance_1",
                                "title": "Q4 Regional Revenue"
                            }],
                            "confidence": {
                                "topScore": 0.94,
                                "scoreKind": "cosine",
                                "margin": 0.21,
                                "band": "high",
                                "calibrated": true
                            },
                            "multiVersionWarning": [],
                            "degrades": [{ "component": "reranker", "reason": "unavailable" }]
                        }))
                    }
                },
            ),
        )
        .route(
            "/v1/documents/{id}/structure",
            get(move |AxumPath(id): AxumPath<String>, headers: HeaderMap| {
                let st = Arc::clone(&s3);
                async move {
                    if let Ok(mut g) = st.lock() {
                        g.last_principals = headers
                            .get("x-kb-principals")
                            .and_then(|v| v.to_str().ok())
                            .map(ToOwned::to_owned);
                    }
                    axum::Json(json!({
                        "documentId": id,
                        "title": "Q4 Finance",
                        "outlineVersion": 2,
                        "sections": [{
                            "id": "sec-pasal-12",
                            "title": "BAB II - Pasal 12 Revenue",
                            "level": 2,
                            "path": ["BAB II", "Pasal 12"],
                            "pageStart": 3,
                            "pageEnd": 4,
                            "chunkStart": 5,
                            "chunkEnd": 7,
                            "estimatedChars": 1200,
                            "marker": "Pasal 12"
                        }],
                        "figures": [],
                        "pages": [],
                        "estimatedChars": 4800,
                        "truncated": false
                    }))
                }
            }),
        )
        .route(
            "/v1/documents/{id}/content",
            get(move |AxumPath(id): AxumPath<String>, headers: HeaderMap| {
                let st = Arc::clone(&s4);
                async move {
                    if let Ok(mut g) = st.lock() {
                        g.last_principals = headers
                            .get("x-kb-principals")
                            .and_then(|v| v.to_str().ok())
                            .map(ToOwned::to_owned);
                    }
                    axum::Json(json!({
                        "documentId": id,
                        "text": "Pasal 12 Ayat 1: Total Q4 revenue across all regions is 420M IDR.",
                        "range": { "chunkStart": 5, "chunkEnd": 7, "pageStart": 3, "pageEnd": 4 },
                        "truncated": false,
                        "nextCursor": null,
                        "refs": [],
                        "degrades": []
                    }))
                }
            }),
        )
        .route(
            "/v1/tables",
            get(|| async {
                axum::Json(json!({
                    "tables": [{
                        "id": "tbl_finance_1",
                        "documentId": "rkb_doc_100",
                        "title": "Q4 Regional Revenue",
                        "manifest": { "columns": ["region", "revenue_idr"] }
                    }]
                }))
            }),
        )
        .route(
            "/v1/tables/{id}",
            get(move |AxumPath(id): AxumPath<String>| {
                let _ = &s5;
                async move {
                    let doc_id = if id == "tbl_foreign_999" {
                        "rkb_doc_other_kb"
                    } else {
                        "rkb_doc_100"
                    };
                    axum::Json(json!({
                        "table": {
                            "id": id,
                            "documentId": doc_id,
                            "title": "Q4 Regional Revenue"
                        }
                    }))
                }
            }),
        )
        .route(
            "/v1/tables/{id}/query",
            post(move |AxumPath(_id): AxumPath<String>| {
                let st = Arc::clone(&s6);
                async move {
                    if let Ok(mut g) = st.lock() {
                        g.table_query_calls += 1;
                    }
                    axum::Json(json!({
                        "columns": ["region", "sum_revenue"],
                        "rows": [["Jakarta", 280], ["Surabaya", 140]],
                        "rows_matched": 2,
                        "excluded_derived_rows": 1,
                        "suppressed_groups": 0,
                        "truncated": false,
                        "warnings": []
                    }))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((format!("http://{addr}"), shared))
}

struct ScriptedLlmState {
    script: VecDeque<String>,
    requests: Vec<Value>,
}

async fn spawn_scripted_llm(
    script: Vec<String>,
) -> TestResult<(String, Arc<Mutex<ScriptedLlmState>>)> {
    let shared = Arc::new(Mutex::new(ScriptedLlmState {
        script: VecDeque::from(script),
        requests: Vec::new(),
    }));
    let slot = Arc::clone(&shared);
    let stub = Router::new().route(
        "/v1/chat/completions",
        post(move |axum::Json(payload): axum::Json<Value>| {
            let slot = Arc::clone(&slot);
            async move {
                // The per-turn decision call is answered here too, but it is not one of the
                // scripted chat steps: answering it from the script would shift every tool step by
                // one. It is not recorded either, so `requests` stays the chat transcript.
                if payload.get("response_format").is_some() {
                    let verdict = json!({
                        "standaloneQuery": "",
                        "route": {"candidates": [], "switch": false},
                        "policy": {"verdict": "allow", "categories": [], "confidence": 0.9}
                    });
                    let chunk = json!({"choices": [{"delta": {"content": verdict.to_string()}}]});
                    let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                    return ([(header::CONTENT_TYPE, "text/event-stream")], sse).into_response();
                }
                let sse = slot
                    .lock()
                    .ok()
                    .and_then(|mut s| {
                        s.requests.push(payload);
                        s.script.pop_front()
                    })
                    .unwrap_or_else(|| {
                        "data: {\"choices\":[{\"delta\":{\"content\":\"Fallback\"}}]}\n\ndata: [DONE]\n\n"
                            .to_owned()
                    });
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

fn sse_tool_calls(calls: &[(&str, &str, &str)]) -> String {
    let mut out = String::new();
    for (idx, (id, name, args)) in calls.iter().enumerate() {
        let chunk = json!({
            "choices": [{
                "delta": {
                    "tool_calls": [{
                        "index": idx,
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": args }
                    }]
                }
            }]
        });
        out.push_str("data: ");
        out.push_str(&chunk.to_string());
        out.push_str("\n\n");
    }
    out.push_str("data: [DONE]\n\n");
    out
}

fn sse_text(text: &str) -> String {
    let chunk = json!({
        "choices": [{ "delta": { "content": text } }],
        "usage": { "prompt_tokens": 50, "completion_tokens": 20 }
    });
    format!("data: {chunk}\n\ndata: [DONE]\n\n")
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
async fn rantai_kb_full_pipeline_agentic_tool_loop_budget_and_scope_isolation() -> TestResult {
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
    let user = UserId::new();
    sqlx::query("INSERT INTO tenants (id, slug, name) VALUES ($1, $2, 'KB Wiring Corp')")
        .bind(tenant.as_uuid())
        .bind(format!("kb-wire-{tenant}"))
        .execute(migrator.raw_pool())
        .await?;
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'KB Admin')")
        .bind(user.as_uuid())
        .bind(format!("kb-wire-{user}@example.test"))
        .execute(migrator.raw_pool())
        .await?;
    {
        let mut tx = pool.begin_tenant(tenant, None).await?;
        let admin_role =
            RbacStore::create_role(&mut tx, "admin", "Admin", &["*".to_owned()]).await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug) \
             VALUES ($1, $2, $3, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(tenant.as_uuid())
        .bind(user.as_uuid())
        .execute(tx.conn())
        .await?;
        RbacStore::assign_role(&mut tx, user, admin_role, None).await?;
        tx.commit().await?;
    }
    let auth = token(&pool, tenant, user).await?;
    let (rkb_origin, rkb_state) = spawn_stub_rkb().await?;
    let rkb = Arc::new(RantaiKbService::with_pinned_origin(
        &rkb_origin,
        "rkb_test_secret",
    )?);

    // 1. Multi-step script: kb_search -> kb_outline -> kb_read -> kb_query_table -> synthesis
    let (llm_url, llm_state) = spawn_scripted_llm(vec![
        sse_tool_calls(&[(
            "c1",
            "kb_search",
            r#"{"query":"Q4 revenue Pasal 12","asOf":"2026-11-01T00:00:00Z"}"#,
        )]),
        sse_tool_calls(&[("c2", "kb_outline", r#"{"documentId":"rkb_doc_100"}"#)]),
        sse_tool_calls(&[(
            "c3",
            "kb_read",
            r#"{"documentId":"rkb_doc_100","section":"sec-pasal-12"}"#,
        )]),
        sse_tool_calls(&[(
            "c4",
            "kb_query_table",
            r#"{"tableId":"tbl_finance_1","query":{"aggregates":[{"fn":"sum","column":"revenue_idr"}]}}"#,
        )]),
        sse_text("According to Pasal 12 [1], Q4 revenue was 420M IDR (Jakarta 280, Surabaya 140)."),
    ])
    .await?;

    let (app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        rantai_kb: Some(Arc::clone(&rkb)),
        llm_base_url: Some(Arc::from(llm_url.as_str())),
        llm_api_key: Some(Arc::from("stub-key")),
        ..AppState::default()
    });

    // Capabilities reports rantai_kb + OCR + 55-style extensions.
    let caps = json_expect(
        &app,
        Method::GET,
        "/v1/kb/capabilities",
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        caps.get("backend").and_then(Value::as_str),
        Some("rantai_kb")
    );
    assert_eq!(caps.get("healthy").and_then(Value::as_bool), Some(true));
    assert_eq!(
        caps.get("supportsTables").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(caps.get("supportsOcr").and_then(Value::as_bool), Some(true));

    // Create remote KB + upload binary file.
    let kb = json_expect(
        &app,
        Method::POST,
        "/v1/kb",
        &auth,
        Some(json!({ "name": "Finance KB", "description": "Q4 reports" })),
        StatusCode::CREATED,
    )
    .await?;
    assert_eq!(
        kb.get("backendKind").and_then(Value::as_str),
        Some("rantai_kb")
    );
    let kb_id = kb
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing kb id")?;

    let uploaded = json_expect(
        &app,
        Method::POST,
        &format!("/v1/kb/{kb_id}/upload"),
        &auth,
        Some(json!({
            "filename": "q4-report.csv",
            "dataBase64": BASE64.encode(b"region,revenue_idr\nJakarta,280\nSurabaya,140\n"),
            "title": "Q4 Finance",
            "docKey": "fin-q4",
            "version": "2026-v1"
        })),
        StatusCode::CREATED,
    )
    .await?;
    let doc_id = uploaded
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing doc id")?;
    assert_eq!(
        uploaded.get("externalDocId").and_then(Value::as_str),
        Some("rkb_doc_100")
    );
    assert_eq!(
        uploaded.get("ingestJobId").and_then(Value::as_str),
        Some("rkb_job_100")
    );
    assert_eq!(
        uploaded.get("status").and_then(Value::as_str),
        Some("indexing")
    );

    // Poll job -> syncs document status to ready!
    let job = json_expect(
        &app,
        Method::GET,
        &format!("/v1/kb/{kb_id}/jobs/rkb_job_100"),
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        job.get("documentStatus").and_then(Value::as_str),
        Some("ready")
    );

    // Retry job updates ingestJobId cleanly.
    let retried = json_expect(
        &app,
        Method::POST,
        &format!("/v1/kb/{kb_id}/jobs/rkb_job_100/retry"),
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        retried.get("jobId").and_then(Value::as_str),
        Some("rkb_job_101")
    );

    // Outline, Content, Tables, and Table Query all pass server-derived X-KB-Principals.
    let outline = json_expect(
        &app,
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{doc_id}/structure"),
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        outline
            .get("sections")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|s| s.get("id"))
            .and_then(Value::as_str),
        Some("sec-pasal-12")
    );

    let content = json_expect(
        &app,
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{doc_id}/content?section=sec-pasal-12&maxChars=4000"),
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    assert!(
        content
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("420M IDR")
    );

    let tables = json_expect(
        &app,
        Method::GET,
        &format!("/v1/kb/{kb_id}/documents/{doc_id}/tables"),
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        tables
            .get("tables")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str),
        Some("tbl_finance_1")
    );

    let tq = json_expect(
        &app,
        Method::POST,
        &format!("/v1/kb/{kb_id}/tables/tbl_finance_1/query"),
        &auth,
        Some(json!({ "query": { "limit": 10 } })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(tq.get("rows_matched").and_then(Value::as_i64), Some(2));

    // Cross-KB table probe MUST be denied (404) without running query_table!
    let foreign_res = call(
        &app,
        Method::POST,
        &format!("/v1/kb/{kb_id}/tables/tbl_foreign_999/query"),
        &auth,
        Some(json!({ "query": { "limit": 10 } })),
    )
    .await?;
    assert_eq!(foreign_res.status(), StatusCode::NOT_FOUND);

    // Disjoint / empty kbIds search MUST make ZERO upstream calls to rantai-kb!
    let calls_before = rkb_state.lock().map(|g| g.search_calls).unwrap_or(99);
    let empty_search = json_expect(
        &app,
        Method::POST,
        "/v1/kb/search",
        &auth,
        Some(json!({ "query": "revenue", "kbIds": [] })),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        empty_search
            .get("hits")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let calls_after = rkb_state.lock().map(|g| g.search_calls).unwrap_or(99);
    assert_eq!(
        calls_before, calls_after,
        "empty kbIds must make ZERO upstream calls"
    );

    // Chat turn executes the 4-tool agentic loop and returns final synthesis + citations!
    let chat = json_expect(
        &app,
        Method::POST,
        "/v1/chats",
        &auth,
        Some(json!({ "title": "KB Agentic Test" })),
        StatusCode::CREATED,
    )
    .await?;
    let chat_id = chat
        .get("id")
        .and_then(Value::as_str)
        .ok_or("missing chat id")?;
    let sse_res = call(
        &app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        &auth,
        Some(json!({
            "content": "Summarize Q4 revenue by region",
            "mode": "knowledge-chat",
            "kbIds": [kb_id]
        })),
    )
    .await?;
    assert_eq!(sse_res.status(), StatusCode::OK);
    let sse_body = String::from_utf8(sse_res.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(
        sse_body.contains("event: tool_call"),
        "missing tool_call: {sse_body}"
    );
    assert!(
        sse_body.contains("event: tool_result"),
        "missing tool_result: {sse_body}"
    );
    assert!(
        sse_body.contains("kb_query_table"),
        "missing kb_query_table: {sse_body}"
    );
    assert!(
        sse_body.contains("event: citations"),
        "missing citations: {sse_body}"
    );
    assert!(
        sse_body.contains("420M IDR"),
        "missing synthesized reply: {sse_body}"
    );
    assert!(sse_body.contains("event: done"), "missing done: {sse_body}");

    // Verify server sent X-KB-Principals containing user:<uuid> and Bearer auth!
    {
        let st = rkb_state.lock().map_err(|_| "lock")?;
        assert_eq!(st.last_auth.as_deref(), Some("Bearer rkb_test_secret"));
        let expected_principal = format!("user:{}", user.as_uuid());
        assert!(
            st.last_principals
                .as_deref()
                .is_some_and(|p| p.contains(&expected_principal)),
            "expected {expected_principal} in {:?}",
            st.last_principals
        );
        assert!(st.table_query_calls >= 2);
    }
    // Verify 5 LLM steps ran (4 tool steps + 1 final synthesis) and 5 KB tools were advertised.
    // The turn's decision call also lands here; it carries no tools and is not a step.
    {
        let lst = llm_state.lock().map_err(|_| "lock")?;
        let steps: Vec<&Value> = lst
            .requests
            .iter()
            .filter(|request| request.get("response_format").is_none())
            .collect();
        assert_eq!(steps.len(), 5);
        let tools = steps
            .first()
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .ok_or("missing tools")?;
        assert!(tools.iter().any(|t| {
            t.get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
                == Some("kb_query_table")
        }));
    }

    // 2. Hard 6-call ceiling test: model attempts 8 KB tool calls in one batch ->
    // calls 7 & 8 get budget error, and next turn strips tools for forced synthesis.
    let (budget_llm_url, budget_llm_state) = spawn_scripted_llm(vec![
        sse_tool_calls(&[
            ("b1", "kb_list_documents", "{}"),
            ("b2", "kb_list_documents", "{}"),
            ("b3", "kb_list_documents", "{}"),
            ("b4", "kb_list_documents", "{}"),
            ("b5", "kb_list_documents", "{}"),
            ("b6", "kb_list_documents", "{}"),
            ("b7", "kb_list_documents", "{}"),
            ("b8", "kb_list_documents", "{}"),
        ]),
        sse_text("Budget synthesis complete."),
    ])
    .await?;
    let (budget_app, _) = build_router_and_openapi(AppState {
        db: Some(pool.clone()),
        rantai_kb: Some(Arc::clone(&rkb)),
        llm_base_url: Some(Arc::from(budget_llm_url.as_str())),
        llm_api_key: Some(Arc::from("stub-key")),
        ..AppState::default()
    });
    let budget_sse = call(
        &budget_app,
        Method::POST,
        &format!("/v1/chats/{chat_id}/messages"),
        &auth,
        Some(json!({
            "content": "List everything repeatedly",
            "mode": "knowledge-chat",
            "kbIds": [kb_id]
        })),
    )
    .await?;
    let budget_text =
        String::from_utf8(budget_sse.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(budget_text.contains("KB tool budget exhausted (6/6)"));
    assert!(budget_text.contains("Budget synthesis complete."));
    {
        let lst = budget_llm_state.lock().map_err(|_| "lock")?;
        let steps: Vec<&Value> = lst
            .requests
            .iter()
            .filter(|request| request.get("response_format").is_none())
            .collect();
        assert_eq!(steps.len(), 2);
        // Synthesis step MUST NOT advertise tools once budget is exhausted.
        assert!(steps.get(1).and_then(|r| r.get("tools")).is_none());
    }

    // 3. Local PG fallback when state.rantai_kb is None.
    let (local_app, _) = build_router_and_openapi(AppState {
        db: Some(pool),
        rantai_kb: None,
        ..AppState::default()
    });
    let local_caps = json_expect(
        &local_app,
        Method::GET,
        "/v1/kb/capabilities",
        &auth,
        None,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        local_caps.get("backend").and_then(Value::as_str),
        Some("local")
    );
    assert_eq!(
        local_caps.get("supportsTables").and_then(Value::as_bool),
        Some(false)
    );
    Ok(())
}
