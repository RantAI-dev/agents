//! M3-B proof: the authorization gate runs before any upstream call, the SSRF-pinned client
//! forwards the tenant header, and RRF fusion is deterministic. The stub is an in-process axum
//! server on loopback; only `allow_loopback_for_tests` bypasses DNS pinning for it.

mod page_numbers;

use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

use agents_kb::{
    CitationHit, InMemoryKnowledgeStub, KeyCheck, KnowledgeError, KnowledgePort,
    KnowledgeSearchRequest, PGVECTOR_HNSW_ITERATIVE_SCAN_SQL, PGVECTOR_HNSW_MAX_SCAN_TUPLES,
    RantaiKbClient, RantaiKbService, rrf_merge,
};
use agents_kernel::TenantId;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::Value;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use uuid::Uuid;

type BoxError = Box<dyn Error + Send + Sync>;

const KB_ALLOWED: &str = "01900000-0000-7000-8000-000000000001";
const KB_DENIED: &str = "01900000-0000-7000-8000-000000000002";
const DOC_A: &str = "01900000-0000-7000-8000-000000000011";
const CHUNK_A: &str = "01900000-0000-7000-8000-000000000012";
const ID_A: &str = "01900000-0000-7000-8000-000000000021";
const ID_B: &str = "01900000-0000-7000-8000-000000000022";
const ID_C: &str = "01900000-0000-7000-8000-000000000023";
const ID_D: &str = "01900000-0000-7000-8000-000000000024";

fn id(text: &str) -> Uuid {
    text.parse().unwrap_or_else(|_| Uuid::nil())
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    tenant_header: String,
    body: Value,
}

#[derive(Clone, Default)]
struct StubState {
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    response: Arc<Vec<Value>>,
}

async fn search_stub(
    State(state): State<StubState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<Json<Value>, axum::http::StatusCode> {
    let tenant_header = headers
        .get("X-Tenant-Id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    state
        .requests
        .lock()
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?
        .push(CapturedRequest {
            tenant_header,
            body,
        });
    state.calls.fetch_add(1, Ordering::Relaxed);
    Ok(Json(json!({ "data": state.response.as_slice() })))
}

async fn start_stub(
    state: StubState,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), BoxError> {
    let app = Router::new()
        .route("/v1/search", post(search_stub))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

fn captured(state: &StubState) -> Result<Vec<CapturedRequest>, BoxError> {
    let guard = state
        .requests
        .lock()
        .map_err(|_| "stub request log poisoned")?;
    Ok(guard.clone())
}

fn request(
    tenant_id: TenantId,
    knowledge_base_ids: Vec<Uuid>,
    query: &str,
) -> KnowledgeSearchRequest {
    KnowledgeSearchRequest {
        tenant_id,
        knowledge_base_ids,
        query: query.to_owned(),
        top_k: 5,
        filters: None,
    }
}

fn sample_hit() -> Result<CitationHit, BoxError> {
    Ok(CitationHit {
        document_id: id(DOC_A),
        chunk_id: id(CHUNK_A),
        title: "Refund policy".to_owned(),
        page_number: Some(7),
        snippet: "Refunds are issued within 14 days.".to_owned(),
        score: 0.91,
    })
}

#[tokio::test]
async fn search_authorized_strips_denied_kb_ids_before_the_upstream_call() -> Result<(), BoxError> {
    let hit = sample_hit()?;
    let state = StubState {
        response: Arc::new(vec![serde_json::to_value(&hit)?]),
        ..StubState::default()
    };
    let (addr, server) = start_stub(state.clone()).await?;
    let client = RantaiKbClient::allow_loopback_for_tests(format!("http://{addr}/v1/search"))?;

    let tenant = TenantId::new();
    let allowed = id(KB_ALLOWED);
    let denied = id(KB_DENIED);
    let hits = client
        .search_authorized(
            request(tenant, vec![allowed, denied], "refund policy"),
            &[allowed],
        )
        .await?;

    assert_eq!(
        hits,
        vec![hit],
        "upstream citation must be returned cleanly"
    );
    assert_eq!(state.calls.load(Ordering::Relaxed), 1);

    let requests = captured(&state)?;
    let sent = requests.first().ok_or("stub received no request")?;
    assert_eq!(sent.tenant_header, tenant.to_string());
    let sent_ids = sent
        .body
        .get("knowledgeBaseIds")
        .and_then(Value::as_array)
        .ok_or("missing knowledgeBaseIds in upstream body")?;
    let allowed_text = allowed.to_string();
    let denied_text = denied.to_string();
    assert_eq!(sent_ids.len(), 1, "denied KB id must not reach rantai-kb");
    assert_eq!(
        sent_ids.first().and_then(Value::as_str),
        Some(allowed_text.as_str())
    );
    assert!(
        sent_ids
            .iter()
            .all(|value| value.as_str() != Some(denied_text.as_str())),
        "denied KB id leaked upstream"
    );
    assert_eq!(
        sent.body.get("query").and_then(Value::as_str),
        Some("refund policy")
    );
    assert_eq!(sent.body.get("topK").and_then(Value::as_u64), Some(5));
    server.abort();
    Ok(())
}

#[tokio::test]
async fn zero_authorized_kbs_make_zero_http_requests() -> Result<(), BoxError> {
    let state = StubState {
        response: Arc::new(vec![serde_json::to_value(sample_hit()?)?]),
        ..StubState::default()
    };
    let (addr, server) = start_stub(state.clone()).await?;
    let client = RantaiKbClient::allow_loopback_for_tests(format!("http://{addr}/v1/search"))?;
    let tenant = TenantId::new();
    let allowed = id(KB_ALLOWED);

    // Negative control: intersection is empty, so no request may reach even a live stub.
    let empty = client
        .search_authorized(request(tenant, vec![allowed], "refund policy"), &[])
        .await?;
    assert!(empty.is_empty());
    assert_eq!(state.calls.load(Ordering::Relaxed), 0);
    assert!(captured(&state)?.is_empty());

    // Positive control: the same stub answers when the caller is granted the KB.
    let hits = client
        .search_authorized(request(tenant, vec![allowed], "refund policy"), &[allowed])
        .await?;
    assert_eq!(hits.len(), 1);
    assert_eq!(state.calls.load(Ordering::Relaxed), 1);

    // A second negative control against an unreachable endpoint: if the guard were removed,
    // this would fail with KnowledgeError::Transport instead of Ok(empty).
    let dead = RantaiKbClient::allow_loopback_for_tests("http://127.0.0.1:1/v1/search")?;
    let empty = dead
        .search_authorized(request(tenant, vec![allowed], "refund policy"), &[])
        .await?;
    assert!(empty.is_empty());
    server.abort();
    Ok(())
}

#[tokio::test]
async fn in_memory_port_applies_the_same_authorization_gate() -> Result<(), BoxError> {
    let stub = InMemoryKnowledgeStub::new(vec![sample_hit()?]);
    let denied = id(KB_DENIED);
    let hits = stub
        .search_authorized(
            request(TenantId::new(), vec![denied], "refund policy"),
            &[id(KB_ALLOWED)],
        )
        .await?;
    assert!(hits.is_empty());
    assert_eq!(stub.backend_name(TenantId::new()), "in-memory");
    Ok(())
}

#[test]
fn rrf_fuses_probes_boosts_overlap_and_breaks_ties_by_id() -> Result<(), BoxError> {
    let (a, b, c, d) = (id(ID_A), id(ID_B), id(ID_C), id(ID_D));
    // b and c appear in both probes at (1,2)/(2,1): equal boosted scores, b wins by id.
    // a and d appear once each at rank 3: equal scores, a wins by id.
    let hits = rrf_merge(&[b, c, a], &[c, b, d], 60.0, 10);
    assert_eq!(hits.len(), 4);

    let top = hits.first().ok_or("missing top hit")?;
    assert_eq!(top.id, b);
    assert_eq!(top.lexical_rank, Some(1));
    assert_eq!(top.vector_rank, Some(2));
    let boosted = 1.0 / 61.0 + 1.0 / 62.0;
    assert!((top.score - boosted).abs() < 1e-12);

    let second = hits.get(1).ok_or("missing second hit")?;
    assert_eq!(second.id, c);
    assert_eq!(second.lexical_rank, Some(2));
    assert_eq!(second.vector_rank, Some(1));
    assert_eq!(second.score, top.score, "symmetric ranks must tie");
    assert!(top.id < second.id, "tie must be broken by ascending id");
    assert!(top.score > 1.0 / 61.0, "overlap must boost the score");

    let third = hits.get(2).ok_or("missing third hit")?;
    let fourth = hits.get(3).ok_or("missing fourth hit")?;
    assert_eq!(third.id, a);
    assert_eq!(fourth.id, d);
    assert!((third.score - 1.0 / 63.0).abs() < 1e-12);
    assert_eq!(third.score, fourth.score, "rank-3 hits must tie");
    assert!(third.id < fourth.id, "tie must be broken by ascending id");

    let limited = rrf_merge(&[b, c, a], &[c, b, d], 60.0, 2);
    let expected_top: Vec<_> = hits.iter().take(2).copied().collect();
    assert_eq!(
        limited, expected_top,
        "limit must keep the highest-ranked hits"
    );

    let deduped = rrf_merge(&[a, a, b], &[a], 60.0, 10);
    assert_eq!(deduped.len(), 2);
    let dedup_top = deduped.first().ok_or("missing deduped top hit")?;
    assert_eq!(dedup_top.id, a);
    assert_eq!(dedup_top.lexical_rank, Some(1));
    assert_eq!(dedup_top.vector_rank, Some(1));

    assert!(rrf_merge(&[a], &[b], 60.0, 0).is_empty());
    assert_eq!(
        PGVECTOR_HNSW_ITERATIVE_SCAN_SQL,
        "SET LOCAL hnsw.iterative_scan = 'relaxed_order'"
    );
    assert_eq!(PGVECTOR_HNSW_MAX_SCAN_TUPLES, 20_000);
    Ok(())
}

/// Answers every connection with `answer` and closes it.
async fn raw_service(answer: &'static str) -> Result<RantaiKbService, BoxError> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = [0_u8; 4096];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(answer.as_bytes()).await;
        }
    });
    Ok(RantaiKbService::with_pinned_origin(origin, "key")?)
}

#[tokio::test]
async fn a_file_whose_end_cannot_be_told_is_refused() -> Result<(), BoxError> {
    let whole = raw_service("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nfile").await?;
    let file = whole.get_document_raw("doc", &[]).await?;
    assert_eq!(file.bytes().await?.as_ref(), b"file");

    // It may be all of the file, or what came before the connection broke.
    let open_ended = raw_service("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nfile").await?;
    let refused = open_ended.get_document_raw("doc", &[]).await;
    assert!(matches!(refused, Err(KnowledgeError::Decode)));
    Ok(())
}

#[tokio::test]
async fn a_service_that_is_away_says_nothing_about_the_key() -> Result<(), BoxError> {
    let gone = RantaiKbService::with_pinned_origin("http://127.0.0.1:1", "key")?;
    assert_eq!(gone.check_key().await, KeyCheck::Unknown);
    Ok(())
}
