//! `rantai-kb` v1.0.2 integration routes and hybrid search orchestration.
//!
//! All outbound HTTP calls execute strictly OUTSIDE any Postgres `TenantTx` and pass
//! server-derived `X-KB-Principals` (`user:<uid>`, `group:<org_unit>`) rather than trusting
//! client headers or model-supplied scopes.

use std::collections::HashMap;

use agents_auth::sessions::{ActorRef, Principal};
use agents_db::rbac::AccessLevel;
use agents_kb::{
    ContentSelector, KnowledgeError, RemoteConfidenceDto, RemoteContentRange,
    RemoteContentResponse, RemoteMultiVersionWarningDto, RemotePageRangeDto, RemoteSearchRequest,
    RemoteSectionDto, RemoteStructureResponse, RemoteTableQueryResult, RemoteTableRefDto,
    RemoteUploadOptions,
};
use agents_kernel::{ApiError, ErrorCode, format_iso_utc};
use axum::Json;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::dto::{
    KbCapabilitiesDto, KbContentQuery, KbDocumentDto, KbJobDto, KbRetryJobResponse,
    KbTableQueryRequest, KbTablesResponse, UploadKbFileRequest,
};
use super::kb::{DOCUMENT_COLUMNS, DocumentRow, MAX_DOC_PAGES, require_kb};
use super::kb_evidence::{created_document_dto, hash_document_content, persist_citation_evidence};
use super::retrieval::{AuthorizedKbScope, caller_acl_principals, search_local_visible_kbs};
use super::{invalid, not_found, write_error};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::{ApiResult, ChatCitationDto, internal};
use crate::routes_workspace::file_extract::extract_file;

const MAX_KB_UPLOAD_BODY_BYTES: usize = 24 * 1024 * 1024;
pub(super) const MAX_KB_RAW_FILE_BYTES: usize = 16 * 1024 * 1024;
const LOCAL_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "csv", "json", "yaml", "yml", "xml", "html", "pdf", "docx", "xlsx",
    "pptx",
];

#[derive(Debug, Clone, Default)]
pub(crate) struct HybridSearchOptions {
    pub query: String,
    pub limit: usize,
    pub max_per_document: Option<u32>,
    pub document_ids: Option<Vec<String>>,
    pub page_range: Option<RemotePageRangeDto>,
    pub section: Option<String>,
    pub as_of: Option<String>,
    pub include_history: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HybridSearchResult {
    pub hits: Vec<ChatCitationDto>,
    pub confidence: Option<RemoteConfidenceDto>,
    pub degrades: Vec<Value>,
    pub multi_version_warning: Vec<RemoteMultiVersionWarningDto>,
    pub tables: Vec<RemoteTableRefDto>,
    pub backend: String,
}

fn parse_optional_rfc3339(raw: Option<&str>) -> Result<Option<DateTime<Utc>>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    DateTime::parse_from_rfc3339(s)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|_| invalid())
}

pub(super) fn normalize_job_status(remote_status: &str) -> &'static str {
    match remote_status {
        "success" | "succeeded" | "completed" | "ready" => "ready",
        "failed" | "cancelled" | "error" => "failed",
        _ => "indexing",
    }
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

/// Runs authorized hybrid search across `rantai-kb` (for remote KBs) and PG18 FTS (for local KBs).
///
/// Guarantees ZERO outbound HTTP or DB queries when `scope.is_empty()`.
pub(crate) async fn hybrid_kb_search(
    state: &AppState,
    actor: &ActorRef,
    scope: &AuthorizedKbScope,
    opts: &HybridSearchOptions,
) -> Result<HybridSearchResult, ApiError> {
    // Internal helpers still take a session principal; the background one built here carries no
    // session, so a job caller can never lend retrieval a live session it does not have.
    let background = Principal::background(*actor);
    let principal = &background;
    let query = opts.query.trim();
    if scope.is_empty() || query.is_empty() {
        return Ok(HybridSearchResult {
            backend: if state.rantai_kb.is_some() {
                "rantai_kb".to_owned()
            } else {
                "local".to_owned()
            },
            ..HybridSearchResult::default()
        });
    }
    let limit = opts.limit.clamp(1, 50);
    let remote_kb_ids = scope.remote_kb_ids();
    let local_kb_ids = scope.local_kb_ids();

    let mut out = HybridSearchResult {
        backend: if !remote_kb_ids.is_empty() && state.rantai_kb.is_some() {
            "rantai_kb".to_owned()
        } else {
            "local".to_owned()
        },
        ..HybridSearchResult::default()
    };

    let mut fallback_local_ids = local_kb_ids;
    if !remote_kb_ids.is_empty()
        && let Some(rkb) = state.rantai_kb.as_ref()
    {
        let remote_req = RemoteSearchRequest {
            query: query.to_owned(),
            max_chunks: Some(u32::try_from(limit).unwrap_or(10)),
            max_per_document: opts.max_per_document,
            knowledge_base_ids: Some(remote_kb_ids),
            document_ids: opts.document_ids.clone(),
            page_range: opts.page_range.clone(),
            section: opts.section.clone(),
            include_history: opts.include_history,
            as_of: opts.as_of.clone(),
            min_score: None,
        };
        match rkb.search(&remote_req, &scope.principals).await {
            Ok(resp) => {
                out.confidence = resp.confidence;
                out.degrades = resp.degrades;
                out.multi_version_warning = resp.multi_version_warning;
                out.tables = resp.tables;

                // Map external document IDs back to local (doc_id, kb_id, title, filename) in one
                // short tenant-scoped SQL query.
                let ext_ids: Vec<String> =
                    resp.chunks.iter().map(|c| c.document_id.clone()).collect();
                let mut doc_map: HashMap<String, (Uuid, Uuid, String, String)> = HashMap::new();
                if !ext_ids.is_empty() {
                    let mut tx = tenant_tx(state, principal).await?;
                    let rows: Vec<(String, Uuid, Uuid, String, String)> = sqlx::query_as(
                        "SELECT external_doc_id, id, kb_id, title, filename \
                         FROM kb_documents \
                         WHERE kb_id = ANY($1) AND external_doc_id = ANY($2)",
                    )
                    .bind(scope.all_local_ids())
                    .bind(&ext_ids)
                    .fetch_all(tx.conn())
                    .await
                    .map_err(|_| internal())?;
                    tx.commit().await.map_err(|_| internal())?;
                    for (ext, id, kb_id, title, filename) in rows {
                        doc_map.insert(ext, (id, kb_id, title, filename));
                    }
                }
                for chunk in resp.chunks {
                    // A remote chunk with no local mapping must be DROPPED: fabricating a nil or
                    // first-KB UUID would attribute another collection's text to this tenant.
                    let Some((doc_id, kb_id, title, filename)) = doc_map.get(&chunk.document_id)
                    else {
                        continue;
                    };
                    let snippet: String = chunk
                        .content
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(360)
                        .collect();
                    let next_idx = u32::try_from(out.hits.len().saturating_add(1)).unwrap_or(1);
                    out.hits.push(ChatCitationDto {
                        index: next_idx,
                        doc_id: *doc_id,
                        kb_id: *kb_id,
                        title: title.clone(),
                        filename: filename.clone(),
                        snippet,
                        page: chunk.page.unwrap_or(1).max(1),
                        score: chunk.similarity.unwrap_or(0.0),
                        evidence_id: None,
                    });
                }
            }
            Err(_) => {
                // Graceful degrade: record degrade notice and fall back to local PG search for
                // any text stored locally in those KBs.
                out.degrades.push(json!({
                    "component": "rantai_kb",
                    "reason": "upstream_unavailable_fell_back_to_local_fts"
                }));
                fallback_local_ids = scope.all_local_ids();
            }
        }
    } else if !remote_kb_ids.is_empty() {
        fallback_local_ids = scope.all_local_ids();
    }

    if !fallback_local_ids.is_empty() && out.hits.len() < limit {
        let remaining = limit.saturating_sub(out.hits.len());
        let mut tx = tenant_tx(state, principal).await?;
        let local_hits = search_local_visible_kbs(
            &mut tx,
            &fallback_local_ids,
            &scope.principals,
            query,
            remaining,
        )
        .await?;
        tx.commit().await.map_err(|_| internal())?;
        for mut hit in local_hits {
            hit.index = u32::try_from(out.hits.len().saturating_add(1)).unwrap_or(1);
            out.hits.push(hit);
        }
    }

    // Receipts are written once, after the whole result is assembled, so the REST search route and
    // the chat tool loop both hand out verifiable citations.
    persist_citation_evidence(state, principal, &mut out.hits).await;
    Ok(out)
}

/// Synthesizes a clean Outline v2 response from markdown headings or paragraphs for local PG docs.
pub(crate) fn build_local_structure(
    doc_id: Uuid,
    title: &str,
    content: &str,
    page_count: i32,
) -> RemoteStructureResponse {
    let mut sections = Vec::new();
    let mut current_title = title.to_owned();
    let mut current_level = 1;
    let mut current_chars = 0_i64;
    let mut chunk_idx = 0_i32;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let level = i32::try_from(trimmed.chars().take_while(|&c| c == '#').count())
                .unwrap_or(1)
                .clamp(1, 6);
            let heading = trimmed.trim_start_matches('#').trim();
            if !heading.is_empty() {
                if current_chars > 0 || !sections.is_empty() {
                    let idx = sections.len().saturating_add(1);
                    sections.push(RemoteSectionDto {
                        id: format!("sec-{idx}"),
                        title: current_title.clone(),
                        level: current_level,
                        path: vec![current_title.clone()],
                        page_start: Some(1),
                        page_end: Some(page_count.max(1)),
                        chunk_start: chunk_idx,
                        chunk_end: chunk_idx,
                        estimated_chars: current_chars,
                        marker: None,
                    });
                    chunk_idx = chunk_idx.saturating_add(1);
                }
                current_title = heading.to_owned();
                current_level = level;
                current_chars = 0;
                continue;
            }
        }
        current_chars = current_chars.saturating_add(i64::try_from(line.len()).unwrap_or(0));
    }
    let idx = sections.len().saturating_add(1);
    sections.push(RemoteSectionDto {
        id: format!("sec-{idx}"),
        title: current_title.clone(),
        level: current_level,
        path: vec![current_title],
        page_start: Some(1),
        page_end: Some(page_count.max(1)),
        chunk_start: chunk_idx,
        chunk_end: chunk_idx,
        estimated_chars: current_chars,
        marker: None,
    });

    RemoteStructureResponse {
        document_id: doc_id.to_string(),
        title: title.to_owned(),
        outline_version: Some(2),
        sections,
        figures: Vec::new(),
        pages: Vec::new(),
        estimated_chars: Some(i64::try_from(content.chars().count()).unwrap_or(0)),
        truncated: false,
    }
}

/// Reads a bounded slice of local PG document text (matching `rantai-kb` content contract).
pub(crate) fn build_local_content(
    doc_id: Uuid,
    content: &str,
    max_chars: Option<u32>,
) -> RemoteContentResponse {
    let limit = usize::try_from(max_chars.unwrap_or(12_000).clamp(500, 50_000)).unwrap_or(12_000);
    let total = content.chars().count();
    let text: String = content.chars().take(limit).collect();
    RemoteContentResponse {
        document_id: doc_id.to_string(),
        text,
        range: Some(RemoteContentRange {
            chunk_start: 0,
            chunk_end: 0,
            page_start: Some(1),
            page_end: Some(1),
        }),
        truncated: total > limit,
        next_cursor: None,
        refs: Vec::new(),
        degrades: Vec::new(),
    }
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

        // 1. Short auth tx: verify Edit permission & read KB backend kind.
        let (external_kb_id, backend_kind): (String, String) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            let row = sqlx::query_as(
                "SELECT external_kb_id, backend_kind FROM knowledge_base_refs WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(not_found)?;
            tx.commit().await.map_err(|_| internal())?;
            row
        };

        let doc_id = Uuid::now_v7();
        let acl_principals = body.acl_principals.unwrap_or_default();

        // 2. Network/extraction strictly OUTSIDE TenantTx.
        let (external_doc_id, ingest_job_id, status, extracted_text, page_count) =
            if backend_kind == "rantai_kb"
                && let Some(rkb) = state.rantai_kb.as_ref()
            {
                let kb_ids = vec![external_kb_id];
                let ext_ref = doc_id.to_string();
                let eff_from_str = effective_from.map(format_iso_utc);
                let eff_to_str = effective_to.map(format_iso_utc);
                let ingest = rkb
                    .upload_document(&RemoteUploadOptions {
                        filename,
                        bytes: &bytes,
                        title: Some(&title),
                        knowledge_base_ids: &kb_ids,
                        external_ref: Some(&ext_ref),
                        doc_key: body.doc_key.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                        version: body.version.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                        effective_from: eff_from_str.as_deref(),
                        effective_to: eff_to_str.as_deref(),
                        acl_principals: &acl_principals,
                        table_privacy: body.table_privacy.as_deref(),
                    })
                    .await
                    .map_err(|_| ApiError::new(ErrorCode::UpstreamFailed))?;
                let local_status = normalize_job_status(&ingest.status);
                let preview_text = std::str::from_utf8(&bytes)
                    .ok()
                    .filter(|s| !s.contains('\0'))
                    .map(|s| s.chars().take(120_000).collect::<String>())
                    .unwrap_or_default();
                (
                    Some(ingest.id),
                    Some(ingest.job_id),
                    local_status.to_owned(),
                    preview_text,
                    1,
                )
            } else {
                let extracted = extract_file(filename, &bytes)
                    .await
                    .ok_or_else(invalid)?;
                let text = if extracted.extracted_text.trim().is_empty() {
                    format!("Uploaded file: {filename}")
                } else {
                    extracted.extracted_text
                };
                (
                    None,
                    None,
                    "ready".to_owned(),
                    text,
                    extracted.page_count.clamp(1, MAX_DOC_PAGES),
                )
            };

        // 3. Short write tx: persist local document row.
        let mut tx = tenant_tx(&state, &principal).await?;
        require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
        let (sha, duplicate_of) = hash_document_content(&mut tx, id, &extracted_text).await?;
        let row: DocumentRow = sqlx::query_as(&format!(
            "INSERT INTO kb_documents \
             (id, tenant_id, kb_id, title, source_type, filename, content_text, page_count, status, \
              external_doc_id, ingest_job_id, doc_key, doc_version, effective_from, effective_to, \
              acl_principals, content_sha256) \
             VALUES ($1, $2, $3, $4, 'document', $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
             RETURNING {DOCUMENT_COLUMNS}"
        ))
        .bind(doc_id)
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(&title)
        .bind(filename)
        .bind(extracted_text)
        .bind(page_count)
        .bind(status)
        .bind(external_doc_id)
        .bind(ingest_job_id)
        .bind(body.doc_key.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .bind(body.version.as_deref().map(str::trim).filter(|s| !s.is_empty()))
        .bind(effective_from)
        .bind(effective_to)
        .bind(&acl_principals)
        .bind(&sha)
        .fetch_one(tx.conn())
        .await
        .map_err(write_error)?;
        tx.commit().await.map_err(|_| internal())?;
        Ok((StatusCode::CREATED, Json(created_document_dto(row, duplicate_of))).into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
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
        {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::View).await?;
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM kb_documents WHERE kb_id = $1 AND ingest_job_id = $2)",
            )
            .bind(id)
            .bind(&job_id)
            .fetch_one(tx.conn())
            .await
            .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            if !exists {
                return Err(not_found());
            }
        }

        let job = rkb.get_job(&job_id).await.map_err(kb_upstream_error)?;
        let document_status = normalize_job_status(&job.status).to_owned();

        let mut tx = tenant_tx(&state, &principal).await?;
        // Scope the status write to the exact job we just polled: a retry can swap
        // `ingest_job_id` between the read above and this write, and an unscoped write by
        // (kb_id, doc_id) would then mark the fresh job with the stale result.
        let updated = sqlx::query(
            "UPDATE kb_documents SET status = $1, error_message = $2 \
             WHERE tenant_id = $3 AND kb_id = $4 AND ingest_job_id = $5",
        )
        .bind(&document_status)
        .bind(job.error.as_deref())
        .bind(principal.tenant_id.as_uuid())
        .bind(id)
        .bind(&job_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?
        .rows_affected();
        tx.commit().await.map_err(|_| internal())?;
        if updated == 0 {
            return Err(not_found());
        }

        Ok(Json(KbJobDto {
            job,
            document_status,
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
    responses((status = 200, body = KbRetryJobResponse), (status = 404))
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
        let doc_id: Uuid = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_kb(&mut tx, principal.user_id, id, AccessLevel::Edit).await?;
            let row = sqlx::query_scalar(
                "SELECT id FROM kb_documents WHERE kb_id = $1 AND ingest_job_id = $2",
            )
            .bind(id)
            .bind(&job_id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(not_found)?;
            tx.commit().await.map_err(|_| internal())?;
            row
        };

        let new_job_id = rkb.retry_job(&job_id).await.map_err(kb_upstream_error)?;

        let mut tx = tenant_tx(&state, &principal).await?;
        sqlx::query(
            "UPDATE kb_documents SET ingest_job_id = $1, status = 'indexing', error_message = NULL \
             WHERE kb_id = $2 AND id = $3",
        )
        .bind(&new_job_id)
        .bind(id)
        .bind(doc_id)
        .execute(tx.conn())
        .await
        .map_err(|_| internal())?;
        tx.commit().await.map_err(|_| internal())?;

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
        Ok(Json(build_local_structure(
            doc.id,
            &doc.title,
            &doc.content_text,
            doc.page_count,
        ))
        .into_response())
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
    responses((status = 200, body = RemoteContentResponse), (status = 404))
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
        let doc = load_doc_for_read(&state, &principal, id, doc_id).await?;
        if let (Some(rkb), Some(ext_id)) =
            (state.rantai_kb.as_ref(), doc.external_doc_id.as_deref())
        {
            let selector = if let Some(cursor) = query.cursor.filter(|s| !s.trim().is_empty()) {
                ContentSelector::Cursor(cursor)
            } else if let Some(sec) = query.section.filter(|s| !s.trim().is_empty()) {
                ContentSelector::Section(sec)
            } else if let (Some(start), Some(end)) = (query.page_start, query.page_end) {
                ContentSelector::PageRange { start, end }
            } else if let (Some(start), Some(end)) = (query.chunk_start, query.chunk_end) {
                ContentSelector::ChunkRange { start, end }
            } else {
                ContentSelector::Whole
            };
            let content = rkb
                .get_document_content(ext_id, &selector, query.max_chars, &doc.principals)
                .await
                .map_err(kb_upstream_error)?;
            return Ok(Json(content).into_response());
        }
        Ok(Json(build_local_content(
            doc.id,
            &doc.content_text,
            query.max_chars,
        ))
        .into_response())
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
