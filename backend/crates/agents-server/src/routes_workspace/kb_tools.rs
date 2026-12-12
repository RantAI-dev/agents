//! Bounded multi-step agentic KB tool loop shared by Workspace Chat and Agent Test.
//!
//! Exposes all five `rantai-kb` reading capabilities (`kb_search`, `kb_list_documents`,
//! `kb_outline`, `kb_read`, `kb_query_table`) behind the server-computed `AuthorizedKbScope`
//! with a hard 6-call ceiling per user turn and seamless local PG18 fallback.

use std::collections::BTreeMap;
use std::time::Instant;

use agents_auth::sessions::{ActorRef, Principal};
use agents_guard::CompiledPolicy;
use agents_kb::{ContentSelector, KnowledgeError, RemotePageRangeDto};
use agents_llm::client::{LlmClient, LlmDelta, LlmError, LlmRequest};
use agents_memory::{MemoryPolicyDecision, sanitize_markdown_images};

use serde_json::{Value, json};
use uuid::Uuid;

use super::chat_guard::{OutputGuard, mask_input_json};
use agents_runtime::stream::StreamEventKind;

use super::common::ChatCitationDto;
use super::kb_tool_output::{ToolExecOutput, truncate_json_for_model};
use super::kb_turn_result::AgenticTurnResult;
use super::mcp_dispatch::{
    AuthorizedBoundPipeline, AuthorizedMcpTool, McpDispatchOutcome, dispatch_mcp_tool,
    record_tool_event,
};
use super::memory_tools::{execute_memory_tool, is_memory_tool};
use super::output_guard::AnswerWatch;
use crate::AppState;
use crate::routes_kb_mcp::kb_evidence::persist_tool_evidence;
use crate::routes_kb_mcp::kb_remote::{
    HybridSearchOptions, build_local_content, build_local_structure, hybrid_kb_search,
    normalize_table_query,
};
use crate::routes_kb_mcp::pipeline_runs::run_bound_pipeline;
use crate::routes_kb_mcp::retrieval::AuthorizedKbScope;
use crate::routes_prisms_billing::shared::{tenant_tx, tenant_tx_for_actor};

pub(crate) use super::sse_emitter::SseEmitter;

pub(crate) const MAX_KB_TOOL_CALLS: usize = 6;
const MAX_TOTAL_TOOL_CALLS: usize = 8;
const MAX_AGENT_STEPS: usize = 7;

pub(crate) use super::kb_tool_schemas::{is_kb_tool, kb_tool_definitions};

#[derive(Debug, Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

pub(crate) struct AgenticLoopContext<'a> {
    pub kb_scope: &'a AuthorizedKbScope,
    pub mcp_tools: &'a [AuthorizedMcpTool],
    pub bound_pipelines: &'a [AuthorizedBoundPipeline],
    pub memory_policy: Option<MemoryPolicyDecision>,
    pub session_id: Option<Uuid>,
    pub cite_sources: bool,
    pub record_telemetry: bool,
    pub agent_id: Option<Uuid>,
    pub agent_version_id: Option<Uuid>,
    pub run_id: Uuid,
    /// Present on the workspace chat path: every assistant delta is masked through it.
    pub policy: Option<&'a CompiledPolicy>,
}

/// Renumbers tool-emitted citations so their bracketed markers continue the caller's existing
/// block (`[base + 1]`, `[base + 2]`, ...) and match the merged list persisted on the message.
/// A failed tool result with no citations; keeps every error branch one line.
fn tool_error(summary: &str, error: &str) -> ToolExecOutput {
    ToolExecOutput {
        ok: false,
        summary: summary.to_owned(),
        payload: json!({ "error": error }),
        new_citations: Vec::new(),
    }
}

/// The free text a model puts in a knowledge search, table query or pipeline input. It leaves for a
/// search or embedding provider, and the model may have read the original in a document.
fn mask_search_args(rules: &CompiledPolicy, args: &mut Value) {
    for key in ["query", "section", "input"] {
        if let Some(value) = args.get_mut(key) {
            mask_input_json(rules, value);
        }
    }
}

fn renumber_citations(hits: &mut [ChatCitationDto], base: usize) {
    for (offset, hit) in hits.iter_mut().enumerate() {
        hit.index = u32::try_from(base.saturating_add(offset).saturating_add(1)).unwrap_or(1);
    }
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
    actor: &ActorRef,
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
    let mut tx = tenant_tx_for_actor(state, actor).await.ok()?;
    let row = if let Ok(uuid) = Uuid::parse_str(trimmed) {
        sqlx::query_as::<_, (Uuid, Uuid, String, String, String, i32, Option<String>)>(
            "SELECT id, kb_id, title, filename, content_text, page_count, external_doc_id \
             FROM kb_documents WHERE kb_id = ANY($1) AND (id = $2 OR external_doc_id = $3) \
               AND (cardinality(acl_principals) = 0 OR acl_principals && $4) LIMIT 1",
        )
        .bind(&local_kbs)
        .bind(uuid)
        .bind(trimmed)
        .bind(&scope.principals)
        .fetch_optional(tx.conn())
        .await
        .ok()?
    } else {
        sqlx::query_as::<_, (Uuid, Uuid, String, String, String, i32, Option<String>)>(
            "SELECT id, kb_id, title, filename, content_text, page_count, external_doc_id \
             FROM kb_documents WHERE kb_id = ANY($1) AND external_doc_id = $2 \
               AND (cardinality(acl_principals) = 0 OR acl_principals && $3) LIMIT 1",
        )
        .bind(&local_kbs)
        .bind(trimmed)
        .bind(&scope.principals)
        .fetch_optional(tx.conn())
        .await
        .ok()?
    };
    let _ = tx.commit().await;
    row
}

async fn execute_kb_tool(
    state: &AppState,
    actor: &ActorRef,
    scope: &AuthorizedKbScope,
    name: &str,
    args: &Value,
    citation_offset: usize,
) -> ToolExecOutput {
    // Helpers below that still take a session principal get the background one (no session).
    let background = Principal::background(*actor);
    let principal = &background;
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
                        resolve_scoped_doc(state, actor, scope, raw).await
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
                actor,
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
                    // Renumber from the caller's existing citation block: the model sees the
                    // same bracketed number that the merged, persisted citation list carries.
                    let mut hits = res.hits;
                    renumber_citations(&mut hits, citation_offset);
                    let count = hits.len();
                    let band = res
                        .confidence
                        .as_ref()
                        .map(|c| c.band.as_str())
                        .unwrap_or("n/a");
                    let summary = format!("{count} hits (confidence: {band})");
                    let payload = json!({
                        "backend": res.backend,
                        "hits": &hits,
                        "confidence": res.confidence,
                        "tables": res.tables,
                        "multiVersionWarning": res.multi_version_warning,
                        "degrades": res.degrades,
                    });
                    ToolExecOutput {
                        ok: true,
                        summary,
                        payload,
                        new_citations: hits,
                    }
                }
                Err(_) => tool_error("Search failed", "kb_search_failed"),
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
                     FROM kb_documents WHERE kb_id = ANY($1) \
                       AND (cardinality(acl_principals) = 0 OR acl_principals && $3) \
                     ORDER BY id DESC LIMIT $2",
                )
                .bind(&local_kbs)
                .bind(limit)
                .bind(&scope.principals)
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
                Err(()) => tool_error("Failed to list documents", "list_documents_failed"),
            }
        }
        "kb_outline" => {
            let raw_id = args.get("documentId").and_then(Value::as_str).unwrap_or("");
            let Some((doc_id, _kb_id, title, _filename, content_text, page_count, ext_id)) =
                resolve_scoped_doc(state, actor, scope, raw_id).await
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
                resolve_scoped_doc(state, actor, scope, raw_id).await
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
            let content = if let (Some(rkb), Some(ext)) =
                (state.rantai_kb.as_ref(), ext_id.as_deref())
            {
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
                    // The local row is a stale mirror, not an authorization source: it may
                    // only stand in when upstream is unreachable, never when upstream said
                    // "you may not read this" (403) or "this does not exist" (404).
                    Err(KnowledgeError::Transport | KnowledgeError::Upstream) => {
                        build_local_content(doc_id, &content_text, max_chars)
                    }
                    Err(KnowledgeError::Forbidden) => {
                        return tool_error("Document access denied upstream", "document_forbidden");
                    }
                    Err(KnowledgeError::NotFound) => {
                        return tool_error("Document not found upstream", "document_not_found");
                    }
                    Err(
                        KnowledgeError::InvalidEndpoint
                        | KnowledgeError::Egress(_)
                        | KnowledgeError::Decode,
                    ) => {
                        return tool_error("Knowledge backend unavailable", "kb_unavailable");
                    }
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
            let mut cite = ChatCitationDto {
                index: u32::try_from(citation_offset.saturating_add(1)).unwrap_or(1),
                doc_id,
                kb_id,
                title,
                filename,
                snippet,
                page,
                score: 1.0,
                evidence_id: None,
            };
            // A read is a `section` receipt: the quoted text is a slice of the document, not a chunk.
            cite.evidence_id = persist_tool_evidence(state, principal, &cite, "section").await;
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
            let local_doc: Option<(Uuid, Uuid, String, String)> = async {
                let mut tx = tenant_tx(state, principal).await.ok()?;
                let row: Option<(Uuid, Uuid, String, String)> = sqlx::query_as(
                    "SELECT id, kb_id, title, filename FROM kb_documents \
                     WHERE kb_id = ANY($1) AND external_doc_id = $2 \
                       AND (cardinality(acl_principals) = 0 OR acl_principals && $3) LIMIT 1",
                )
                .bind(&local_kbs)
                .bind(&table.document_id)
                .bind(&scope.principals)
                .fetch_optional(tx.conn())
                .await
                .ok()?;
                let _ = tx.commit().await;
                row
            }
            .await;
            let Some((doc_id, kb_id, title, filename)) = local_doc else {
                return ToolExecOutput {
                    ok: false,
                    summary: "Table outside authorized scope".to_owned(),
                    payload: json!({ "error": "table_not_in_scope" }),
                    new_citations: Vec::new(),
                };
            };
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
                    // Numeric answers produced from a table query must appear in Sources,
                    // otherwise the prose can cite figures no receipt supports.
                    let table_name = table
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .unwrap_or(table_id)
                        .to_owned();
                    let columns = if result.columns.is_empty() {
                        table.header.clone()
                    } else {
                        result.columns.clone()
                    };
                    let snippet: String = format!(
                        "Table \"{table_name}\": {} rows matched across {} columns ({})",
                        result.rows_matched,
                        columns.len(),
                        columns.join(", ")
                    )
                    .chars()
                    .take(360)
                    .collect();
                    let mut receipt = ChatCitationDto {
                        index: u32::try_from(citation_offset.saturating_add(1)).unwrap_or(1),
                        doc_id,
                        kb_id,
                        title,
                        filename,
                        snippet,
                        page: 1,
                        score: 1.0,
                        evidence_id: None,
                    };
                    // Durable, or the figures this receipt supports cannot be re-checked later.
                    receipt.evidence_id =
                        persist_tool_evidence(state, principal, &receipt, "table_query").await;
                    ToolExecOutput {
                        ok: true,
                        summary,
                        payload: serde_json::to_value(&result).unwrap_or_else(|_| json!({})),
                        new_citations: vec![receipt],
                    }
                }
                Err(_) => tool_error("Table query failed", "table_query_failed"),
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

/// Runs the bounded multi-step agentic LLM loop across KB tools, live MCP tools, and bound pipelines.
#[allow(clippy::too_many_arguments, reason = "one argument per stream input")]
pub(crate) async fn run_agentic_llm_loop(
    state: &AppState,
    actor: &ActorRef,
    client: &LlmClient,
    mut request: LlmRequest,
    ctx: &AgenticLoopContext<'_>,
    initial_citations: Vec<ChatCitationDto>,
    emitter: &mut SseEmitter,
    mut watch: AnswerWatch<'_>,
) -> AgenticTurnResult {
    // Tool dispatch and evidence helpers still take a session principal; hand them the
    // background one (no session) built from the actor this loop was invoked with.
    let background = Principal::background(*actor);
    let principal = &background;
    let mut reply = String::new();
    // Every assistant delta is masked before it is emitted or accumulated (design §4.3).
    let mut guard = OutputGuard::new(ctx.policy);
    let mut citations = if ctx.cite_sources {
        initial_citations
    } else {
        Vec::new()
    };
    let mut tools_called: Vec<String> = Vec::new();
    let mut total_input_tokens = 0_u64;
    let mut total_output_tokens = 0_u64;
    let mut kb_calls_used = 0_usize;
    let mut total_calls_used = 0_usize;
    let mut failed = false;
    // A provider refusal withdraws the answer; it is not a run failure.
    let mut model_refused = false;

    for step in 0..MAX_AGENT_STEPS {
        let mut step_text = String::new();
        let mut pending: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
        let mut started_indices: Vec<usize> = Vec::new();
        let mut step_in = 0_u64;
        let mut step_out = 0_u64;

        // The guard holds a handle to this cancellation: an enforced violation stops the stream.
        let mut stream = client.stream(request.clone(), watch.cancel.clone());
        while let Some(delta) = stream.next_delta().await {
            match delta {
                Ok(LlmDelta::Text(part)) => {
                    let safe = sanitize_markdown_images(&part, &state.image_proxy_prefix);
                    let text = guard.push(&safe);
                    if text.is_empty() {
                        continue;
                    }
                    step_text.push_str(&text);
                    reply.push_str(&text);
                    // The guard reads what the client already has; it never holds the delta back.
                    watch.push(&text);
                    emitter.emit(StreamEventKind::MessageDelta { text }).await;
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
                Err(error) => {
                    if error == LlmError::Refused {
                        model_refused = true;
                        failed = false;
                    } else {
                        // A cancellation the answer guard asked for is a policy stop, not a failure.
                        failed = !watch.stops_writes();
                    }
                    break;
                }
            }
        }
        total_input_tokens = total_input_tokens.saturating_add(step_in);
        total_output_tokens = total_output_tokens.saturating_add(step_out);

        if failed || pending.is_empty() {
            break;
        }

        let calls: Vec<PendingToolCall> = pending.into_values().collect();
        // §4.3 "Limit": a write tool must not start once the answer has been flagged. KB tools
        // only read, so they still run and the turn can still finish with a grounded answer.
        if calls.iter().any(|call| !is_kb_tool(&call.name)) && watch.stops_writes() {
            break;
        }
        let any_supported = calls.iter().any(|c| {
            is_kb_tool(&c.name)
                || (is_memory_tool(&c.name) && ctx.memory_policy.is_some())
                || ctx.mcp_tools.iter().any(|t| t.alias_name == c.name)
                || ctx.bound_pipelines.iter().any(|p| p.alias_name == c.name)
        });
        if !any_supported {
            break;
        }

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
            let mut parsed_args: Value =
                serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
            let knowledge_bound = is_kb_tool(&call.name)
                || ctx
                    .bound_pipelines
                    .iter()
                    .any(|p| p.alias_name == call.name);
            if let Some(rules) = ctx.policy
                && knowledge_bound
            {
                mask_search_args(rules, &mut parsed_args);
            }
            let mut approval_request: Option<Value> = None;
            let mut approval_required = false;
            let mut tool_kind = "other";
            let mut canonical_name = call.name.clone();

            let exec = if total_calls_used >= MAX_TOTAL_TOOL_CALLS {
                ToolExecOutput {
                    ok: false,
                    summary: format!(
                        "Tool budget exhausted ({MAX_TOTAL_TOOL_CALLS}/{MAX_TOTAL_TOOL_CALLS})"
                    ),
                    payload: json!({
                        "error": "tool_budget_exhausted",
                        "instruction": agents_prompts::prompt(agents_prompts::PromptId::ToolBudget).text,
                    }),
                    new_citations: Vec::new(),
                }
            } else if is_kb_tool(&call.name) {
                tool_kind = "kb";
                if kb_calls_used >= MAX_KB_TOOL_CALLS {
                    ToolExecOutput {
                        ok: false,
                        summary: format!(
                            "KB tool budget exhausted ({MAX_KB_TOOL_CALLS}/{MAX_KB_TOOL_CALLS})"
                        ),
                        payload: json!({
                            "error": "kb_tool_budget_exhausted",
                            "maxCalls": MAX_KB_TOOL_CALLS,
                            "instruction": agents_prompts::prompt(agents_prompts::PromptId::ToolBudget).text,
                        }),
                        new_citations: Vec::new(),
                    }
                } else {
                    kb_calls_used = kb_calls_used.saturating_add(1);
                    total_calls_used = total_calls_used.saturating_add(1);
                    execute_kb_tool(
                        state,
                        actor,
                        ctx.kb_scope,
                        &call.name,
                        &parsed_args,
                        citations.len(),
                    )
                    .await
                }
            } else if is_memory_tool(&call.name)
                && let Some(policy) = ctx.memory_policy
            {
                tool_kind = "memory";
                total_calls_used = total_calls_used.saturating_add(1);
                let mut out = execute_memory_tool(
                    state,
                    principal,
                    policy,
                    ctx.session_id.unwrap_or_else(Uuid::nil),
                    &call.name,
                    &parsed_args,
                )
                .await;
                // Cards and past chats keep what was typed; the model gets the masked copy.
                if let Some(rules) = ctx.policy {
                    mask_input_json(rules, &mut out.payload);
                }
                ToolExecOutput {
                    ok: out.ok,
                    summary: out.summary,
                    payload: out.payload,
                    new_citations: Vec::new(),
                }
            } else if let Some(mcp_tool) = ctx.mcp_tools.iter().find(|t| t.alias_name == call.name)
            {
                tool_kind = "mcp";
                canonical_name = mcp_tool.tool_name.clone();
                total_calls_used = total_calls_used.saturating_add(1);
                match dispatch_mcp_tool(state, principal, mcp_tool, &parsed_args).await {
                    McpDispatchOutcome::Executed {
                        ok,
                        summary,
                        payload,
                    } => ToolExecOutput {
                        ok,
                        summary,
                        payload,
                        new_citations: Vec::new(),
                    },
                    McpDispatchOutcome::ApprovalRequired {
                        summary,
                        approval_request: req,
                        payload,
                    } => {
                        approval_required = true;
                        approval_request = Some(req);
                        ToolExecOutput {
                            ok: false,
                            summary,
                            payload,
                            new_citations: Vec::new(),
                        }
                    }
                }
            } else if let Some(pipe) = ctx
                .bound_pipelines
                .iter()
                .find(|p| p.alias_name == call.name)
            {
                tool_kind = "pipeline";
                canonical_name = pipe.name.clone();
                total_calls_used = total_calls_used.saturating_add(1);
                let pipe_input = parsed_args.get("input").and_then(Value::as_str);
                let k = Some(ctx.kb_scope);
                match run_bound_pipeline(state, principal, pipe.pipeline_id, pipe_input, k).await {
                    Ok((ok, summary, payload)) => ToolExecOutput {
                        ok,
                        summary,
                        payload,
                        new_citations: Vec::new(),
                    },
                    Err(_) => ToolExecOutput {
                        ok: false,
                        summary: format!("Pipeline '{}' failed", pipe.name),
                        payload: json!({ "error": "pipeline_execution_failed" }),
                        new_citations: Vec::new(),
                    },
                }
            } else {
                ToolExecOutput {
                    ok: false,
                    summary: "Unknown tool".to_owned(),
                    payload: json!({ "error": "unknown_tool" }),
                    new_citations: Vec::new(),
                }
            };

            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            tools_called.push(canonical_name.clone());
            if ctx.record_telemetry {
                record_tool_event(
                    state,
                    principal,
                    ctx.agent_id,
                    ctx.agent_version_id,
                    ctx.run_id,
                    tool_kind,
                    &canonical_name,
                    exec.ok,
                    approval_required,
                    elapsed_ms,
                )
                .await;
            }
            if ctx.cite_sources && !exec.new_citations.is_empty() {
                merge_citations(&mut citations, exec.new_citations);
            }
            emitter
                .emit(StreamEventKind::ToolResult {
                    call_id: call.id.clone(),
                    name: Some(call.name.clone()),
                    summary: Some(exec.summary),
                    ok: Some(exec.ok),
                    elapsed_ms: Some(elapsed_ms),
                    approval_request,
                })
                .await;
            request.messages.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "name": call.name,
                "content": truncate_json_for_model(&exec.payload),
            }));
        }

        if kb_calls_used >= MAX_KB_TOOL_CALLS {
            request.tools.retain(|t| {
                !t.pointer("/function/name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| is_kb_tool(name) || is_memory_tool(name))
            });
        }
        if total_calls_used >= MAX_TOTAL_TOOL_CALLS
            || step + 2 >= MAX_AGENT_STEPS
            || request.tools.is_empty()
        {
            request.tools.clear();
            request.messages.push(json!({
                "role": "system",
                "content": agents_prompts::prompt(agents_prompts::PromptId::ToolLoop).text,
            }));
        }
    }

    guard.flush(&mut reply, emitter).await;
    let (mut answer, pii_output) = guard.verdict(&reply);
    if model_refused {
        answer = answer.withdrawn_for_model_refusal();
    }

    AgenticTurnResult {
        reply,
        citations,
        tools_called,
        input_tokens: total_input_tokens,
        output_tokens: total_output_tokens,
        failed,
        answer,
        pii_output,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit() -> ChatCitationDto {
        ChatCitationDto {
            index: 1,
            doc_id: Uuid::nil(),
            kb_id: Uuid::nil(),
            title: "Doc".to_owned(),
            filename: "doc.md".to_owned(),
            snippet: "snippet".to_owned(),
            page: 1,
            score: 1.0,
            evidence_id: None,
        }
    }

    #[test]
    fn tool_citations_continue_the_existing_block() {
        let mut hits = vec![hit(), hit()];
        renumber_citations(&mut hits, 3);
        let indices: Vec<u32> = hits.iter().map(|hit| hit.index).collect();
        assert_eq!(indices, vec![4, 5]);
    }

    #[test]
    fn tool_citations_start_at_one_without_a_presearch_block() {
        let mut hits = vec![hit()];
        renumber_citations(&mut hits, 0);
        assert_eq!(hits.first().map(|hit| hit.index), Some(1));
    }
}
