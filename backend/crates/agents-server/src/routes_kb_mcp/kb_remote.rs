//! `rantai-kb` v1.0.2 integration routes.
//!
//! All outbound HTTP calls execute strictly OUTSIDE any Postgres `TenantTx` and pass
//! server-derived `X-KB-Principals` (`user:<uid>`, `group:<org_unit>`) rather than trusting
//! client headers or model-supplied scopes.

use agents_auth::sessions::Principal;
use agents_db::TenantTx;
use agents_db::rbac::AccessLevel;
use agents_kb::{
    KnowledgeError, RemoteContentResponse, RemoteStructureResponse, RemoteTableQueryResult,
};
use agents_kernel::{ApiError, ErrorCode};
use agents_worker::kb_ingest::{IngestRun, store_outcome};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::doc_access::document_acl;
use super::dto::{
    KbCapabilitiesDto, KbContentQuery, KbDocumentDto, KbJobDto, KbRetryJobResponse,
    KbTableQueryRequest, KbTablesResponse, UploadKbFileRequest,
};
use super::kb::{MAX_DOC_PAGES, require_kb};
use super::kb_indexing::{Indexed, KbBackend, NewDocument, send, store_document, to_the_end};
use super::kb_local_reader::{LocalDocument, build_local_structure, read_local};
use super::retrieval::caller_acl_principals;
use super::{invalid, not_found};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, internal};
use crate::routes_workspace::file_extract::Pages;

const MAX_KB_UPLOAD_BODY_BYTES: usize = 24 * 1024 * 1024;
pub(super) const MAX_KB_RAW_FILE_BYTES: usize = 16 * 1024 * 1024;
/// How much of a text file is kept here when the service holds the file itself.
pub(super) const REMOTE_PREVIEW_CHARS: usize = 120_000;
const LOCAL_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "csv", "json", "yaml", "yml", "xml", "html", "pdf", "docx", "xlsx",
    "pptx",
];

pub(super) fn parse_optional_rfc3339(raw: Option<&str>) -> Result<Option<DateTime<Utc>>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(s)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|_| invalid())
}

/// A text somebody filled in, without the blanks around it.
pub(super) fn filled(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Maps a `rantai-kb` failure onto a caller-visible code without leaking upstream text.
///
/// `403`/`404` must stay distinguishable: the caller is told "not found / not allowed here",
/// while a transport or decode failure is an upstream fault, never an empty result.
pub(super) fn kb_upstream_error(err: KnowledgeError) -> ApiError {
    match err {
        KnowledgeError::Forbidden | KnowledgeError::NotFound => not_found(),
        KnowledgeError::InvalidEndpoint
        | KnowledgeError::Egress(_)
        | KnowledgeError::Transport
        | KnowledgeError::Upstream
        | KnowledgeError::Rejected
        | KnowledgeError::Decode => ApiError::new(ErrorCode::UpstreamFailed),
    }
}

/// Fills required `rantai-kb` `TableQuery` defaults (`select`, `filter`, `group_by`, `order_by`,
/// `include_derived`) when callers or LLMs pass a partial query object.
pub(crate) fn normalize_table_query(raw: &Value, default_columns: &[String]) -> Value {
    let mut map = raw.as_object().cloned().unwrap_or_default();
    if !map.contains_key("select") {
        let cols: Vec<Value> = default_columns
            .iter()
            .map(|c| json!({ "column": c }))
            .collect();
        map.insert("select".to_owned(), Value::Array(cols));
    }
    if !map.contains_key("filter") {
        map.insert("filter".to_owned(), Value::Array(Vec::new()));
    }
    if !map.contains_key("group_by") {
        map.insert("group_by".to_owned(), Value::Array(Vec::new()));
    }
    if !map.contains_key("order_by") {
        map.insert("order_by".to_owned(), Value::Array(Vec::new()));
    }
    if !map.contains_key("include_derived") {
        map.insert("include_derived".to_owned(), Value::Bool(false));
    }
    Value::Object(map)
}

#[utoipa::path(
    get, path = "/v1/kb/capabilities", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    responses((status = 200, body = KbCapabilitiesDto))
)]
async fn get_kb_capabilities(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let _principal = authenticate(&state, &method, &uri, &headers).await?;
        if let Some(rkb) = state.rantai_kb.as_ref() {
            let (health_res, formats_res) = tokio::join!(rkb.health(), rkb.formats());
            let (healthy, version, tier, backends) = match health_res {
                Ok(h) => (h.ok, h.version, h.tier, h.backends),
                Err(_) => (false, "unavailable".to_owned(), "unknown".to_owned(), None),
            };
            let (extensions, max_file_bytes) = match formats_res {
                Ok(f) if !f.extensions.is_empty() => (
                    f.extensions,
                    if f.max_file_bytes > 0 {
                        f.max_file_bytes
                    } else {
                        u64::try_from(MAX_KB_RAW_FILE_BYTES).unwrap_or(16_777_216)
                    },
                ),
                _ => (
                    LOCAL_EXTENSIONS.iter().map(|s| (*s).to_owned()).collect(),
                    u64::try_from(MAX_KB_RAW_FILE_BYTES).unwrap_or(16_777_216),
                ),
            };
            let supports_ocr = backends
                .as_ref()
                .and_then(|b| b.ocr.as_ref())
                .is_some_and(|o| o.state == "ready");
            return Ok(Json(KbCapabilitiesDto {
                backend: "rantai_kb".to_owned(),
                healthy,
                version,
                tier,
                extensions,
                max_file_bytes,
                supports_outline: true,
                supports_tables: true,
                supports_temporal_search: true,
                supports_ocr,
                backends,
            })
            .into_response());
        }
        Ok(Json(KbCapabilitiesDto {
            backend: "local".to_owned(),
            healthy: true,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            tier: "local".to_owned(),
            extensions: LOCAL_EXTENSIONS.iter().map(|s| (*s).to_owned()).collect(),
            max_file_bytes: u64::try_from(MAX_KB_RAW_FILE_BYTES).unwrap_or(16_777_216),
            supports_outline: true,
            supports_tables: false,
            supports_temporal_search: false,
            supports_ocr: false,
            backends: None,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/upload", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path)),
    request_body = UploadKbFileRequest,
    responses((status = 201, body = KbDocumentDto), (status = 400), (status = 404))
)]
async fn upload_kb_file(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<UploadKbFileRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let filename = body.filename.trim();
        if filename.is_empty()
            || filename.chars().count() > 255
            || filename.contains('/')
            || filename.contains('\\')
            || filename.contains('\0')
        {
            return Err(invalid());
        }
        let bytes = BASE64
            .decode(body.data_base64.trim())
            .map(Bytes::from)
            .map_err(|_| invalid())?;
        if bytes.is_empty() || bytes.len() > MAX_KB_RAW_FILE_BYTES {
            return Err(invalid());
        }
        let effective_from = parse_optional_rfc3339(body.effective_from.as_deref())?;
        let effective_to = parse_optional_rfc3339(body.effective_to.as_deref())?;
        let title = body
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(filename)
            .chars()
            .take(200)
            .collect::<String>();

        let mut tx = tenant_tx(&state, &principal).await?;
        let backend = KbBackend::editable(&mut tx, &principal, id).await?;
        tx.commit().await.map_err(|_| internal())?;

        let mut document = NewDocument {
            id: Uuid::now_v7(),
            title,
            source_type: "document".to_owned(),
            filename: filename.to_owned(),
            content_text: String::new(),
            page_count: 1,
            doc_key: filled(body.doc_key),
            doc_version: filled(body.version),
            effective_from,
            effective_to,
            acl_principals: body.acl_principals.unwrap_or_default(),
            table_privacy: body.table_privacy,
        };
        let dto = to_the_end(async move {
            let indexed = if let Some(service) = backend.service(&state) {
                document.content_text = std::str::from_utf8(&bytes)
                    .ok()
                    .filter(|text| !text.contains('\0'))
                    .map(|text| text.chars().take(REMOTE_PREVIEW_CHARS).collect())
                    .unwrap_or_default();
                send(service, &backend, &document, &document.filename, &bytes)
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::UpstreamFailed))?
            } else {
                let extracted = state
                    .file_extractor
                    .extract(&document.filename, &bytes, Pages::TextOnly)
                    .await
                    .ok_or_else(invalid)?;
                document.page_count = extracted.page_count.clamp(1, MAX_DOC_PAGES);
                match extracted.text {
                    Ok(text) => {
                        document.content_text = text;
                        Indexed::local("ready", None)
                    }
                    Err(reason) => Indexed::local("failed", Some(reason.message().to_owned())),
                }
            };
            store_document(&state, &principal, id, &backend, &document, indexed).await
        })
        .await?;
        Ok((StatusCode::CREATED, Json(dto)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

/// The document an ingest job works on, for a caller who may read it. A job says what its document
/// is called and how it fares, so it is as hidden as the document.
async fn readable_job_document(
    tx: &mut TenantTx<'_>,
    principal: &Principal,
    kb_id: Uuid,
    job_id: &str,
) -> Result<IngestRun, ApiError> {
    let principals =
        caller_acl_principals(tx, principal.tenant_id.as_uuid(), principal.user_id).await?;
    sqlx::query_as(&format!(
        "SELECT id, ingest_job_id, ingest_started_at FROM kb_documents \
         WHERE kb_id = $1 AND ingest_job_id = $2 AND {}",
        document_acl("$3")
    ))
    .bind(kb_id)
    .bind(job_id)
    .bind(&principals)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?
    .ok_or_else(not_found)
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/jobs/{jobId}", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("jobId" = String, Path)),
    responses((status = 200, body = KbJobDto), (status = 404))
)]
async fn get_kb_job(
    State(state): State<AppState>,
    Path((id, job_id)): Path<(Uuid, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let rkb = state.rantai_kb.as_ref().ok_or_else(not_found)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
        let run = readable_job_document(&mut tx, &principal, id, &job_id).await?;
        tx.commit().await.map_err(|_| internal())?;

        let job = rkb.get_job(&job_id).await.map_err(kb_upstream_error)?;
        let outcome = job.outcome();

        let mut tx = tenant_tx(&state, &principal).await?;
        let stored = store_outcome(&mut tx, &run, &outcome)
            .await
            .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;
        // A reindex or a delete came first, and this answer is about a job nobody waits for.
        if !stored {
            return Err(not_found());
        }

        Ok(Json(KbJobDto {
            job,
            document_status: outcome.status.to_owned(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/jobs/{jobId}/retry", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("jobId" = String, Path)),
    responses((status = 200, body = KbRetryJobResponse), (status = 404), (status = 409))
)]
async fn retry_kb_job(
    State(state): State<AppState>,
    Path((id, job_id)): Path<(Uuid, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let rkb = state.rantai_kb.as_ref().ok_or_else(not_found)?;
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let run = readable_job_document(&mut tx, &principal, id, &job_id).await?;
        tx.commit().await.map_err(|_| internal())?;

        let new_job_id = rkb.retry_job(&job_id).await.map_err(kb_upstream_error)?;

        let mut tx = tenant_tx(&state, &principal).await?;
        // Fenced on the run that was retried: a reindex may have replaced it in the meantime.
        let updated = sqlx::query(
            "UPDATE kb_documents \
             SET ingest_job_id = $1, status = 'indexing', error_message = NULL, \
                 ingest_started_at = now(), ingest_poll_attempts = 0, \
                 ingest_next_poll_at = now(), updated_at = now() \
             WHERE tenant_id = $2 AND id = $3 AND ingest_job_id = $4 AND ingest_started_at = $5",
        )
        .bind(&new_job_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(run.document_id)
        .bind(&run.job_id)
        .bind(run.started_at)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        tx.commit().await.map_err(|_| internal())?;
        if updated == 0 {
            return Err(ApiError::new(ErrorCode::Conflict));
        }

        Ok(Json(KbRetryJobResponse {
            job_id: new_job_id,
            status: "indexing".to_owned(),
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

struct DocReadRef {
    id: Uuid,
    title: String,
    content_text: String,
    page_count: i32,
    external_doc_id: Option<String>,
    principals: Vec<String>,
}

impl DocReadRef {
    fn local(&self) -> LocalDocument<'_> {
        LocalDocument {
            id: self.id,
            content: &self.content_text,
            page_count: self.page_count,
        }
    }
}

async fn load_doc_for_read(
    state: &AppState,
    principal: &Principal,
    kb_id: Uuid,
    doc_id: Uuid,
) -> Result<DocReadRef, ApiError> {
    let mut tx = tenant_tx(state, principal).await?;
    require_kb(&mut tx, principal.user_id, kb_id, AccessLevel::View).await?;
    let principals =
        caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id).await?;
    let row: (Uuid, String, String, i32, Option<String>) = sqlx::query_as(
        "SELECT id, title, content_text, page_count, external_doc_id \
         FROM kb_documents WHERE kb_id = $1 AND id = $2 \
           AND (cardinality(acl_principals) = 0 OR acl_principals && $3)",
    )
    .bind(kb_id)
    .bind(doc_id)
    .bind(&principals)
    .fetch_optional(tx.conn())
    .await
    .map_err(|_| internal())?
    .ok_or_else(not_found)?;
    tx.commit().await.map_err(|_| internal())?;
    Ok(DocReadRef {
        id: row.0,
        title: row.1,
        content_text: row.2,
        page_count: row.3,
        external_doc_id: row.4,
        principals,
    })
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents/{docId}/structure", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 200, body = RemoteStructureResponse), (status = 404))
)]
async fn get_document_structure(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let doc = load_doc_for_read(&state, &principal, id, doc_id).await?;
        if let (Some(rkb), Some(ext_id)) =
            (state.rantai_kb.as_ref(), doc.external_doc_id.as_deref())
        {
            let structure = rkb
                .get_document_structure(ext_id, &doc.principals)
                .await
                .map_err(kb_upstream_error)?;
            return Ok(Json(structure).into_response());
        }
        Ok(Json(build_local_structure(&doc.local(), &doc.title)).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents/{docId}/content", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(
        ("id" = Uuid, Path),
        ("docId" = Uuid, Path),
        ("section" = Option<String>, Query),
        ("pageStart" = Option<i32>, Query),
        ("pageEnd" = Option<i32>, Query),
        ("chunkStart" = Option<i32>, Query),
        ("chunkEnd" = Option<i32>, Query),
        ("cursor" = Option<String>, Query),
        ("maxChars" = Option<u32>, Query),
    ),
    responses((status = 200, body = RemoteContentResponse), (status = 400), (status = 404))
)]
async fn get_document_content(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Query(query): Query<KbContentQuery>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let selector = query.selector();
        let doc = load_doc_for_read(&state, &principal, id, doc_id).await?;
        if let (Some(rkb), Some(ext_id)) =
            (state.rantai_kb.as_ref(), doc.external_doc_id.as_deref())
        {
            let content = rkb
                .get_document_content(ext_id, &selector, query.max_chars, &doc.principals)
                .await
                .map_err(kb_upstream_error)?;
            return Ok(Json(content).into_response());
        }
        Ok(Json(read_local(&doc.local(), &selector, query.max_chars)?).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents/{docId}/intelligence", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 200, body = Value), (status = 404))
)]
async fn get_document_intelligence(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let doc = load_doc_for_read(&state, &principal, id, doc_id).await?;
        if let (Some(rkb), Some(ext_id)) =
            (state.rantai_kb.as_ref(), doc.external_doc_id.as_deref())
        {
            let intel = rkb
                .get_document_intelligence(ext_id, &doc.principals)
                .await
                .map_err(kb_upstream_error)?;
            return Ok(Json(intel).into_response());
        }
        Ok(Json(json!({ "entities": [], "relations": [] })).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    get, path = "/v1/kb/{id}/documents/{docId}/tables", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("docId" = Uuid, Path)),
    responses((status = 200, body = KbTablesResponse), (status = 404))
)]
async fn list_document_tables(
    State(state): State<AppState>,
    Path((id, doc_id)): Path<(Uuid, Uuid)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let doc = load_doc_for_read(&state, &principal, id, doc_id).await?;
        if let (Some(rkb), Some(ext_id)) =
            (state.rantai_kb.as_ref(), doc.external_doc_id.as_deref())
        {
            let tables = rkb
                .list_tables(Some(ext_id), &doc.principals)
                .await
                .map_err(kb_upstream_error)?;
            return Ok(Json(KbTablesResponse { tables }).into_response());
        }
        Ok(Json(KbTablesResponse { tables: Vec::new() }).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

#[utoipa::path(
    post, path = "/v1/kb/{id}/tables/{tableId}/query", tag = "kb",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path), ("tableId" = String, Path)),
    request_body = KbTableQueryRequest,
    responses((status = 200, body = RemoteTableQueryResult), (status = 400), (status = 404))
)]
async fn query_kb_table(
    State(state): State<AppState>,
    Path((id, table_id)): Path<(Uuid, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<KbTableQueryRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let rkb = state.rantai_kb.as_ref().ok_or_else(not_found)?;
        let principals = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
            let p = caller_acl_principals(&mut tx, principal.tenant_id.as_uuid(), principal.user_id)
                .await?;
            tx.commit().await.map_err(|_| internal())?;
            p
        };

        // Verify the table actually belongs to a document inside this authorized KB.
        let table = rkb
            .get_table(&table_id, &principals)
            .await
            .map_err(kb_upstream_error)?;
        let owns_doc: bool = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let exists = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM kb_documents WHERE kb_id = $1 AND external_doc_id = $2 \
                  AND (cardinality(acl_principals) = 0 OR acl_principals && $3))",
            )
            .bind(id)
            .bind(&table.document_id)
            .bind(&principals)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            exists
        };
        if !owns_doc {
            return Err(not_found());
        }

        let normalized = normalize_table_query(&body.query, &table.header);
        let res = rkb
            .query_table(&table_id, &normalized, &principals)
            .await
            .map_err(kb_upstream_error)?;
        Ok(Json(res).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(get_kb_capabilities))
        .routes(routes!(upload_kb_file))
        .layer(DefaultBodyLimit::max(MAX_KB_UPLOAD_BODY_BYTES))
        .routes(routes!(get_kb_job))
        .routes(routes!(retry_kb_job))
        .routes(routes!(get_document_structure))
        .routes(routes!(get_document_content))
        .routes(routes!(get_document_intelligence))
        .routes(routes!(list_document_tables))
        .routes(routes!(query_kb_table))
}
