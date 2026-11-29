//! Bounded multi-step agentic KB tool loop shared by Workspace Chat and Agent Test.
//!
//! Exposes all five `rantai-kb` reading capabilities (`kb_search`, `kb_list_documents`,
//! `kb_outline`, `kb_read`, `kb_query_table`) behind the server-computed `AuthorizedKbScope`
//! with a hard 6-call ceiling per user turn and seamless local PG18 fallback.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::time::Instant;

use agents_auth::sessions::Principal;
use agents_kb::{ContentSelector, RemotePageRangeDto};
use agents_kernel::RunId;
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmRequest};
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::{StreamEventEnvelope, StreamEventKind};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::common::{ChatCitationDto, envelope_for, frame};
use crate::AppState;
use crate::routes_kb_mcp::kb_remote::{
    HybridSearchOptions, build_local_content, build_local_structure, hybrid_kb_search,
    normalize_table_query,
};
use crate::routes_kb_mcp::retrieval::AuthorizedKbScope;
use crate::routes_prisms_billing::shared::tenant_tx;

/// Assigns durable `{run_id}:{seq}` cursors while forwarding every SSE frame immediately.
pub(crate) struct SseEmitter {
    seq: u64,
    pub frames: Vec<StreamEventEnvelope>,
    tx: mpsc::Sender<Result<String, Infallible>>,
    run_id: RunId,
    open: bool,
}

impl SseEmitter {
    pub(crate) fn new(run_id: RunId, tx: mpsc::Sender<Result<String, Infallible>>) -> Self {
        Self {
            seq: 0,
            frames: Vec::new(),
            tx,
            run_id,
            open: true,
        }
    }

    pub(crate) async fn emit(&mut self, kind: StreamEventKind) {
        let envelope = envelope_for(self.run_id, self.seq, kind);
        self.seq = self.seq.saturating_add(1);
        let text = frame(&envelope);
        if self.open && self.tx.send(Ok(text)).await.is_err() {
            // A disconnected client must not abort persistence or replay publication.
            self.open = false;
        }
        self.frames.push(envelope);
    }
}

pub(crate) const MAX_KB_TOOL_CALLS: usize = 6;
const MAX_AGENT_STEPS: usize = 7;
const MAX_TOOL_OUTPUT_CHARS: usize = 14_000;

pub(crate) const KB_TOOL_NAMES: &[&str] = &[
    "kb_search",
    "kb_list_documents",
    "kb_outline",
    "kb_read",
    "kb_query_table",
];

#[must_use]
pub(crate) fn is_kb_tool(name: &str) -> bool {
    KB_TOOL_NAMES.contains(&name)
}

/// OpenAI function-calling schemas for the 5 `rantai-kb` reading tools.
#[must_use]
pub(crate) fn kb_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "type": "function",
            "function": {
                "name": "kb_search",
                "description": "Hybrid semantic + keyword search across the authorized knowledge bases. Supports versioned/temporal filtering (asOf, includeHistory), per-document caps, pageRange, and section filtering.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "Search query" },
                        "maxChunks": { "type": "integer", "minimum": 1, "maximum": 20 },
                        "maxPerDocument": { "type": "integer", "minimum": 1, "maximum": 10 },
                        "documentIds": { "type": "array", "items": { "type": "string" } },
                        "pageRange": {
                            "type": "object",
                            "properties": {
                                "start": { "type": "integer" },
                                "end": { "type": "integer" }
                            },
                            "required": ["start", "end"]
                        },
                        "section": { "type": "string" },
                        "asOf": { "type": "string", "description": "RFC3339 timestamp for point-in-time document versions" },
                        "includeHistory": { "type": "boolean" }
                    },
                    "required": ["query"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_list_documents",
                "description": "List available documents in the active authorized knowledge bases with their document IDs, titles, versions, and status.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                    }
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_outline",
                "description": "Inspect the hierarchical outline (sections, chapters/BAB/Bagian/Pasal, pages, figures, and extracted tables) of an authorized document before reading exact ranges.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "documentId": { "type": "string", "description": "Document UUID from kb_search or kb_list_documents" }
                    },
                    "required": ["documentId"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_read",
                "description": "Read exact bounded text from an authorized document by section ID, pageStart/pageEnd, chunkStart/chunkEnd, or pagination cursor.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "documentId": { "type": "string" },
                        "section": { "type": "string" },
                        "pageStart": { "type": "integer" },
                        "pageEnd": { "type": "integer" },
                        "chunkStart": { "type": "integer" },
                        "chunkEnd": { "type": "integer" },
                        "cursor": { "type": "string" },
                        "maxChars": { "type": "integer", "minimum": 500, "maximum": 24000 }
                    },
                    "required": ["documentId"]
                }
            }
        }),
        json!({
            "type": "function",
            "function": {
                "name": "kb_query_table",
                "description": "Run a typed JSON filter/aggregation query against an extracted table (CSV/XLSX/PDF) returned by kb_search or kb_outline. NEVER pass SQL strings! Pass a JSON object matching TableQuery: e.g. {\"select\": [{\"agg\": \"sum\", \"column\": \"revenue_idr\", \"as\": \"total\"}], \"filter\": [{\"column\": \"quarter\", \"op\": \"=\", \"value\": \"Q4\"}], \"group_by\": [], \"order_by\": [], \"include_derived\": false, \"limit\": 25}. Supported agg: sum, avg, min, max, count, count_distinct. Supported filter op: =, !=, >, >=, <, <=, contains, in, between.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "tableId": { "type": "string" },
                        "query": {
                            "type": "object",
                            "description": "Typed TableQuery JSON (NOT SQL)",
                            "properties": {
                                "select": {
                                    "type": "array",
                                    "description": "Items like {\"column\":\"region\"} or {\"agg\":\"sum\",\"column\":\"revenue_idr\",\"as\":\"total\"} or {\"agg\":\"count\"}",
                                    "items": { "type": "object" }
                                },
                                "filter": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "column": { "type": "string" },
                                            "op": { "type": "string" },
                                            "value": {}
                                        }
                                    }
                                },
                                "group_by": { "type": "array", "items": { "type": "string" } },
                                "order_by": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "key": { "type": "string" },
                                            "dir": { "type": "string", "enum": ["asc", "desc"] }
                                        }
                                    }
                                },
                                "include_derived": { "type": "boolean" },
                                "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                            }
                        }
                    },
                    "required": ["tableId", "query"]
                }
            }
        }),
    ]
}

#[derive(Debug, Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Debug)]
pub(crate) struct AgenticTurnResult {
    pub reply: String,
    pub citations: Vec<ChatCitationDto>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub failed: bool,
}

struct ToolExecOutput {
    ok: bool,
    summary: String,
    payload: Value,
    new_citations: Vec<ChatCitationDto>,
}

fn truncate_json_for_model(val: &Value) -> String {
    let raw = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_owned());
    if raw.chars().count() <= MAX_TOOL_OUTPUT_CHARS {
        return raw;
    }
    let truncated: String = raw.chars().take(MAX_TOOL_OUTPUT_CHARS).collect();
    json!({
        "truncated": true,
        "preview": truncated,
    })
    .to_string()
}

fn merge_citations(existing: &mut Vec<ChatCitationDto>, incoming: Vec<ChatCitationDto>) {
    for mut cite in incoming {
        let already = existing
            .iter()
            .any(|e| e.doc_id == cite.doc_id && e.page == cite.page && e.snippet == cite.snippet);
        if already {
            continue;
        }
        cite.index = u32::try_from(existing.len().saturating_add(1)).unwrap_or(1);
        existing.push(cite);
    }
}

/// Resolves a model-supplied `documentId` (either local UUID or `external_doc_id`) strictly
/// within `scope.all_local_ids()`. Returns `None` if outside scope.
async fn resolve_scoped_doc(
    state: &AppState,
    principal: &Principal,
    scope: &AuthorizedKbScope,
    raw_id: &str,
) -> Option<(Uuid, Uuid, String, String, String, i32, Option<String>)> {
    let local_kbs = scope.all_local_ids();
    if local_kbs.is_empty() {
        return None;
    }
    let trimmed = raw_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut tx = tenant_tx(state, principal).await.ok()?;
    let row = if let Ok(uuid) = Uuid::parse_str(trimmed) {
        sqlx::query_as::<_, (Uuid, Uuid, String, String, String, i32, Option<String>)>(
            "SELECT id, kb_id, title, filename, content_text, page_count, external_doc_id \
             FROM kb_documents WHERE kb_id = ANY($1) AND (id = $2 OR external_doc_id = $3) LIMIT 1",
        )
        .bind(&local_kbs)
        .bind(uuid)
        .bind(trimmed)
        .fetch_optional(tx.conn())
        .await
        .ok()?
    } else {
        sqlx::query_as::<_, (Uuid, Uuid, String, String, String, i32, Option<String>)>(
            "SELECT id, kb_id, title, filename, content_text, page_count, external_doc_id \
             FROM kb_documents WHERE kb_id = ANY($1) AND external_doc_id = $2 LIMIT 1",
        )
        .bind(&local_kbs)
        .bind(trimmed)
        .fetch_optional(tx.conn())
        .await
        .ok()?
    };
    let _ = tx.commit().await;
    row
}

async fn execute_kb_tool(
    state: &AppState,
    principal: &Principal,
    scope: &AuthorizedKbScope,
    name: &str,
    args: &Value,
) -> ToolExecOutput {
    if scope.is_empty() {
        return ToolExecOutput {
            ok: false,
            summary: "No authorized knowledge bases in scope".to_owned(),
            payload: json!({ "error": "no_authorized_kbs" }),
            new_citations: Vec::new(),
        };
    }

    match name {
        "kb_search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if query.is_empty() {
                return ToolExecOutput {
                    ok: false,
                    summary: "Missing query".to_owned(),
                    payload: json!({ "error": "query is required" }),
                    new_citations: Vec::new(),
                };
            }
            let max_chunks = args
                .get("maxChunks")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(6)
                .clamp(1, 20);
            let max_per_document = args
                .get("maxPerDocument")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok());
            let page_range = args.get("pageRange").and_then(|pr| {
                let start = i32::try_from(pr.get("start")?.as_i64()?).ok()?;
                let end = i32::try_from(pr.get("end")?.as_i64()?).ok()?;
                Some(RemotePageRangeDto { start, end })
            });
            let section = args
                .get("section")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let as_of = args
                .get("asOf")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            let include_history = args.get("includeHistory").and_then(Value::as_bool);

            // Resolve any model-supplied documentIds strictly to authorized external_doc_ids.
            let mut document_ids = None;
            if let Some(arr) = args.get("documentIds").and_then(Value::as_array) {
                let mut resolved = Vec::new();
                for raw in arr.iter().filter_map(Value::as_str) {
                    if let Some((_, _, _, _, _, _, Some(ext))) =
                        resolve_scoped_doc(state, principal, scope, raw).await
                    {
                        resolved.push(ext);
                    }
                }
                if !arr.is_empty() && resolved.is_empty() {
                    return ToolExecOutput {
                        ok: true,
                        summary: "0 matching documents in scope".to_owned(),
                        payload: json!({ "hits": [], "tables": [], "degrades": [] }),
                        new_citations: Vec::new(),
                    };
                }
                if !resolved.is_empty() {
                    document_ids = Some(resolved);
                }
            }

            match hybrid_kb_search(
                state,
                principal,
                scope,
                &HybridSearchOptions {
                    query: query.to_owned(),
                    limit: max_chunks,
                    max_per_document,
                    document_ids,
                    page_range,
                    section,
                    as_of,
                    include_history,
                },
            )
            .await
            {
                Ok(res) => {
                    let count = res.hits.len();
                    let band = res
                        .confidence
                        .as_ref()
                        .map(|c| c.band.as_str())
                        .unwrap_or("n/a");
                    let summary = format!("{count} hits (confidence: {band})");
                    let payload = json!({
                        "backend": res.backend,
                        "hits": res.hits,
                        "confidence": res.confidence,
                        "tables": res.tables,
                        "multiVersionWarning": res.multi_version_warning,
                        "degrades": res.degrades,
                    });
                    ToolExecOutput {
                        ok: true,
                        summary,
                        payload,
                        new_citations: res.hits,
                    }
                }
                Err(_) => ToolExecOutput {
                    ok: false,
                    summary: "Search failed".to_owned(),
                    payload: json!({ "error": "kb_search_failed" }),
                    new_citations: Vec::new(),
                },
            }
        }
        "kb_list_documents" => {
            type ListDocRow = (
                Uuid,
                Uuid,
                String,
                String,
                String,
                Option<String>,
                Option<String>,
            );
            let limit = args
                .get("limit")
                .and_then(Value::as_i64)
                .unwrap_or(20)
                .clamp(1, 50);
            let local_kbs = scope.all_local_ids();
            let docs: Result<Vec<ListDocRow>, ()> = async {
                let mut tx = tenant_tx(state, principal).await.map_err(|_| ())?;
                let rows = sqlx::query_as(
                    "SELECT id, kb_id, title, filename, status, doc_key, doc_version \
                     FROM kb_documents WHERE kb_id = ANY($1) ORDER BY id DESC LIMIT $2",
                )
                .bind(&local_kbs)
                .bind(limit)
                .fetch_all(tx.conn())
                .await
                .map_err(|_| ())?;
                tx.commit().await.map_err(|_| ())?;
                Ok(rows)
            }
            .await;
            match docs {
                Ok(rows) => {
                    let list: Vec<Value> = rows
                        .iter()
                        .map(|(id, kb_id, title, filename, status, doc_key, doc_ver)| {
                            json!({
                                "documentId": id,
                                "kbId": kb_id,
                                "title": title,
                                "filename": filename,
                                "status": status,
                                "docKey": doc_key,
                                "version": doc_ver,
                            })
                        })
                        .collect();
                    ToolExecOutput {
                        ok: true,
                        summary: format!("{} documents listed", list.len()),
                        payload: json!({ "documents": list }),
                        new_citations: Vec::new(),
                    }
                }
                Err(()) => ToolExecOutput {
                    ok: false,
                    summary: "Failed to list documents".to_owned(),
                    payload: json!({ "error": "list_documents_failed" }),
                    new_citations: Vec::new(),
                },
            }
        }
        "kb_outline" => {
            let raw_id = args.get("documentId").and_then(Value::as_str).unwrap_or("");
            let Some((doc_id, _kb_id, title, _filename, content_text, page_count, ext_id)) =
                resolve_scoped_doc(state, principal, scope, raw_id).await
            else {
                return ToolExecOutput {
                    ok: false,
                    summary: "Document not found in scope".to_owned(),
                    payload: json!({ "error": "document_not_in_scope" }),
                    new_citations: Vec::new(),
                };
            };
            if let (Some(rkb), Some(ext)) = (state.rantai_kb.as_ref(), ext_id.as_deref()) {
                let (struct_res, tables_res) = tokio::join!(
                    rkb.get_document_structure(ext, &scope.principals),
                    rkb.list_tables(Some(ext), &scope.principals)
                );
                if let Ok(structure) = struct_res {
                    let tables = tables_res.unwrap_or_default();
                    let summary = format!(
                        "{} sections, {} tables",
                        structure.sections.len(),
                        tables.len()
                    );
                    return ToolExecOutput {
                        ok: true,
                        summary,
                        payload: json!({
                            "documentId": doc_id,
                            "structure": structure,
                            "tables": tables,
                        }),
                        new_citations: Vec::new(),
                    };
                }
            }
            let local = build_local_structure(doc_id, &title, &content_text, page_count);
            let summary = format!("{} sections (local)", local.sections.len());
            ToolExecOutput {
                ok: true,
                summary,
                payload: json!({ "documentId": doc_id, "structure": local, "tables": [] }),
                new_citations: Vec::new(),
            }
        }
        "kb_read" => {
            let raw_id = args.get("documentId").and_then(Value::as_str).unwrap_or("");
            let Some((doc_id, kb_id, title, filename, content_text, _page_count, ext_id)) =
                resolve_scoped_doc(state, principal, scope, raw_id).await
            else {
                return ToolExecOutput {
                    ok: false,
                    summary: "Document not found in scope".to_owned(),
                    payload: json!({ "error": "document_not_in_scope" }),
                    new_citations: Vec::new(),
                };
            };
            let max_chars = args
                .get("maxChars")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .map(|v| v.clamp(500, 12_000));
            let content =
                if let (Some(rkb), Some(ext)) = (state.rantai_kb.as_ref(), ext_id.as_deref()) {
                    let selector = if let Some(cursor) = args
                        .get("cursor")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        ContentSelector::Cursor(cursor.to_owned())
                    } else if let Some(sec) = args
                        .get("section")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        ContentSelector::Section(sec.to_owned())
                    } else if let (Some(start), Some(end)) = (
                        args.get("pageStart")
                            .and_then(Value::as_i64)
                            .and_then(|v| i32::try_from(v).ok()),
                        args.get("pageEnd")
                            .and_then(Value::as_i64)
                            .and_then(|v| i32::try_from(v).ok()),
                    ) {
                        ContentSelector::PageRange { start, end }
                    } else if let (Some(start), Some(end)) = (
                        args.get("chunkStart")
                            .and_then(Value::as_i64)
                            .and_then(|v| i32::try_from(v).ok()),
                        args.get("chunkEnd")
                            .and_then(Value::as_i64)
                            .and_then(|v| i32::try_from(v).ok()),
                    ) {
                        ContentSelector::ChunkRange { start, end }
                    } else {
                        ContentSelector::Whole
                    };
                    match rkb
                        .get_document_content(ext, &selector, max_chars, &scope.principals)
                        .await
                    {
                        Ok(c) => c,
                        Err(_) => build_local_content(doc_id, &content_text, max_chars),
                    }
                } else {
                    build_local_content(doc_id, &content_text, max_chars)
                };
            let snippet: String = content
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(280)
                .collect();
            let page = content
                .range
                .as_ref()
                .and_then(|r| r.page_start)
                .unwrap_or(1)
                .max(1);
            let chars_read = content.text.chars().count();
            let cite = ChatCitationDto {
                index: 1,
                doc_id,
                kb_id,
                title,
                filename,
                snippet,
                page,
                score: 1.0,
            };
            ToolExecOutput {
                ok: true,
                summary: format!("Read {chars_read} chars (p.{page})"),
                payload: serde_json::to_value(&content).unwrap_or_else(|_| json!({})),
                new_citations: vec![cite],
            }
        }
        "kb_query_table" => {
            let table_id = args
                .get("tableId")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let query = args.get("query").cloned().unwrap_or_else(|| json!({}));
            if table_id.is_empty() {
                return ToolExecOutput {
                    ok: false,
                    summary: "Missing tableId".to_owned(),
                    payload: json!({ "error": "tableId is required" }),
                    new_citations: Vec::new(),
                };
            }
            let Some(rkb) = state.rantai_kb.as_ref() else {
                return ToolExecOutput {
                    ok: false,
                    summary: "Table queries require rantai-kb".to_owned(),
                    payload: json!({ "error": "tables_not_available_on_local_backend" }),
                    new_citations: Vec::new(),
                };
            };
            // Verify table belongs to a document inside the authorized KB scope!
            let Ok(table) = rkb.get_table(table_id, &scope.principals).await else {
                return ToolExecOutput {
                    ok: false,
                    summary: "Table not found".to_owned(),
                    payload: json!({ "error": "table_not_found" }),
                    new_citations: Vec::new(),
                };
            };
            let local_kbs = scope.all_local_ids();
            let owns_table: bool = async {
                let mut tx = tenant_tx(state, principal).await.ok()?;
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM kb_documents WHERE kb_id = ANY($1) AND external_doc_id = $2)",
                )
                .bind(&local_kbs)
                .bind(&table.document_id)
                .fetch_one(tx.conn())
                .await
                .ok()?;
                let _ = tx.commit().await;
                Some(exists)
            }
            .await
            .unwrap_or(false);
            if !owns_table {
                return ToolExecOutput {
                    ok: false,
                    summary: "Table outside authorized scope".to_owned(),
                    payload: json!({ "error": "table_not_in_scope" }),
                    new_citations: Vec::new(),
                };
            }
            let normalized = normalize_table_query(&query, &table.header);
            match rkb
                .query_table(table_id, &normalized, &scope.principals)
                .await
            {
                Ok(result) => {
                    let summary = format!(
                        "{} rows returned ({} matched)",
                        result.rows.len(),
                        result.rows_matched
                    );
                    ToolExecOutput {
                        ok: true,
                        summary,
                        payload: serde_json::to_value(&result).unwrap_or_else(|_| json!({})),
                        new_citations: Vec::new(),
                    }
                }
                Err(_) => ToolExecOutput {
                    ok: false,
                    summary: "Table query failed".to_owned(),
                    payload: json!({ "error": "table_query_failed" }),
                    new_citations: Vec::new(),
                },
            }
        }
        _ => ToolExecOutput {
            ok: false,
            summary: "Tool execution not enabled".to_owned(),
            payload: json!({ "error": "external_tool_execution_not_enabled" }),
            new_citations: Vec::new(),
        },
    }
}

/// Runs the bounded multi-step agentic LLM loop (up to 6 KB tool calls + 1 synthesis turn).
#[allow(
    clippy::too_many_arguments,
    reason = "self-contained agentic turn inputs shared by chat_stream and agent_test"
)]
pub(crate) async fn run_agentic_llm_loop(
    state: &AppState,
    principal: &Principal,
    client: &LlmClient,
    mut request: LlmRequest,
    kb_scope: &AuthorizedKbScope,
    cite_sources: bool,
    initial_citations: Vec<ChatCitationDto>,
    emitter: &mut SseEmitter,
) -> AgenticTurnResult {
    let mut reply = String::new();
    let mut citations = if cite_sources {
        initial_citations
    } else {
        Vec::new()
    };
    let mut total_input_tokens = 0_u64;
    let mut total_output_tokens = 0_u64;
    let mut kb_calls_used = 0_usize;
    let mut failed = false;

    for step in 0..MAX_AGENT_STEPS {
        let mut step_text = String::new();
        let mut pending: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
        let mut started_indices: Vec<usize> = Vec::new();
        let mut step_in = 0_u64;
        let mut step_out = 0_u64;

        let mut stream = client.stream(request.clone(), Cancel::never());
        while let Some(delta) = stream.next_delta().await {
            match delta {
                Ok(LlmDelta::Text(part)) => {
                    let safe = sanitize_markdown_images(&part, &state.image_proxy_prefix);
                    if safe.is_empty() {
                        continue;
                    }
                    step_text.push_str(&safe);
                    reply.push_str(&safe);
                    emitter
                        .emit(StreamEventKind::MessageDelta { text: safe })
                        .await;
                }
                Ok(LlmDelta::ToolCallDelta(call)) => {
                    let entry = pending
                        .entry(call.index)
                        .or_insert_with(|| PendingToolCall {
                            id: format!("call-{step}-{}", call.index),
                            name: String::new(),
                            arguments: String::new(),
                        });
                    if let Some(id) = call.id.as_deref().filter(|s| !s.is_empty()) {
                        entry.id = id.to_owned();
                    }
                    if let Some(name) = call.name.as_deref().filter(|s| !s.is_empty()) {
                        entry.name.push_str(name);
                    }
                    if !call.arguments_delta.is_empty() {
                        entry.arguments.push_str(&call.arguments_delta);
                    }
                    if !entry.name.is_empty() && !started_indices.contains(&call.index) {
                        started_indices.push(call.index);
                        emitter
                            .emit(StreamEventKind::ToolCallStarted {
                                call_id: entry.id.clone(),
                                name: entry.name.clone(),
                            })
                            .await;
                    }
                }
                Ok(LlmDelta::Usage(usage)) => {
                    step_in = usage.input_tokens;
                    step_out = usage.output_tokens;
                }
                Ok(LlmDelta::Done) => break,
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        total_input_tokens = total_input_tokens.saturating_add(step_in);
        total_output_tokens = total_output_tokens.saturating_add(step_out);

        if failed || pending.is_empty() {
            break;
        }

        // Only continue the loop when at least one pending call is a live KB tool.
        // External MCP tools are observed via ToolCallStarted only (never fabricated).
        let calls: Vec<PendingToolCall> = pending.into_values().collect();
        let any_kb = calls.iter().any(|c| is_kb_tool(&c.name));
        if !any_kb {
            break;
        }

        // Append assistant tool-call turn to OpenAI message transcript.
        let assistant_tool_calls: Vec<Value> = calls
            .iter()
            .map(|c| {
                json!({
                    "id": c.id,
                    "type": "function",
                    "function": {
                        "name": c.name,
                        "arguments": if c.arguments.trim().is_empty() { "{}" } else { &c.arguments },
                    }
                })
            })
            .collect();
        request.messages.push(json!({
            "role": "assistant",
            "content": if step_text.is_empty() { Value::Null } else { Value::String(step_text) },
            "tool_calls": assistant_tool_calls,
        }));

        for call in calls {
            let started = Instant::now();
            let exec = if is_kb_tool(&call.name) {
                if kb_calls_used >= MAX_KB_TOOL_CALLS {
                    ToolExecOutput {
                        ok: false,
                        summary: format!(
                            "KB tool budget exhausted ({MAX_KB_TOOL_CALLS}/{MAX_KB_TOOL_CALLS})"
                        ),
                        payload: json!({
                            "error": "kb_tool_budget_exhausted",
                            "maxCalls": MAX_KB_TOOL_CALLS,
                            "instruction": "Synthesize your final grounded answer now from the results already retrieved."
                        }),
                        new_citations: Vec::new(),
                    }
                } else {
                    kb_calls_used = kb_calls_used.saturating_add(1);
                    let parsed_args: Value =
                        serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
                    execute_kb_tool(state, principal, kb_scope, &call.name, &parsed_args).await
                }
            } else {
                ToolExecOutput {
                    ok: false,
                    summary: "External tool execution not enabled".to_owned(),
                    payload: json!({ "error": "external_tool_execution_not_enabled" }),
                    new_citations: Vec::new(),
                }
            };
            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            if cite_sources && !exec.new_citations.is_empty() {
                merge_citations(&mut citations, exec.new_citations);
            }
            emitter
                .emit(StreamEventKind::ToolResult {
                    call_id: call.id.clone(),
                    name: Some(call.name.clone()),
                    summary: Some(exec.summary),
                    ok: Some(exec.ok),
                    elapsed_ms: Some(elapsed_ms),
                })
                .await;
            request.messages.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "name": call.name,
                "content": truncate_json_for_model(&exec.payload),
            }));
        }

        // If we hit the tool budget or are entering the final step, disable tools so the model
        // MUST emit a final grounded answer instead of looping indefinitely.
        if kb_calls_used >= MAX_KB_TOOL_CALLS || step + 2 >= MAX_AGENT_STEPS {
            request.tools.clear();
            request.messages.push(json!({
                "role": "system",
                "content": "Tool calling is now closed for this turn. Write your final grounded answer in plain Markdown directly from the tool results already retrieved above. Do not emit any tool call syntax or XML tags."
            }));
        }
    }

    AgenticTurnResult {
        reply,
        citations,
        input_tokens: total_input_tokens,
        output_tokens: total_output_tokens,
        failed,
    }
}
