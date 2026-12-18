//! Bounded multi-step agentic KB tool loop shared by Workspace Chat and Agent Test.
//!
//! Exposes all five `rantai-kb` reading capabilities (`kb_search`, `kb_list_documents`,
//! `kb_outline`, `kb_read`, `kb_query_table`) behind the server-computed `AuthorizedKbScope`
//! with a hard 6-call ceiling per user turn and seamless local PG18 fallback.

use std::collections::BTreeMap;
use std::time::Instant;

use agents_auth::sessions::{ActorRef, Principal};
use agents_guard::CompiledPolicy;
use agents_kb::{ContentSelector, KnowledgeError, RemoteContentResponse, RemotePageRangeDto};
use agents_llm::client::{LlmClient, LlmDelta, LlmError, LlmRequest};
use agents_memory::{MemoryPolicyDecision, StreamingImageSanitizer};
use agents_sandbox::artifact_tags::parse_answer_artifacts;

use serde_json::{Value, json};
use uuid::Uuid;

use super::chat_guard::OutputGuard;
use agents_runtime::stream::StreamEventKind;

use super::common::ChatCitationDto;
use super::kb_citations::{Numbered, number_citations};
use super::kb_tool_output::{MAX_TOOL_OUTPUT_CHARS, ToolExecOutput, truncate_json_for_model};
use super::kb_turn_result::AgenticTurnResult;
use super::mcp_dispatch::{AuthorizedBoundPipeline, AuthorizedMcpTool};
use super::memory_stage::StagedMemory;
use super::memory_tools::is_memory_tool;
use super::output_guard::AnswerWatch;
use super::tool_call_masking::{mask_search_args, transcript_arguments};
use super::tool_calls::{MAX_TOTAL_TOOL_CALLS, ToolBudget, ToolRun, run_tool_call, tool_error};
use super::tool_search::{FIND_TOOLS, ToolSearch};
use crate::AppState;
use crate::routes_kb_mcp::doc_access::document_acl;
use crate::routes_kb_mcp::dto::KbContentQuery;
use crate::routes_kb_mcp::hybrid_search::{
    HybridSearchOptions, SearchedDocument, hybrid_kb_search,
};
use crate::routes_kb_mcp::kb_evidence::persist_tool_evidence;
use crate::routes_kb_mcp::kb_local_reader::{
    LocalDocument, LocalReadError, MIN_READ_CHARS, build_local_structure, read_local,
};
use crate::routes_kb_mcp::kb_remote::normalize_table_query;
use crate::routes_kb_mcp::retrieval::{AuthorizedKbScope, current_scope};
use crate::routes_kb_mcp::service_notices::{
    safe_content, safe_structure, safe_table_result, safe_tables,
};
use crate::routes_prisms_billing::shared::{tenant_tx, tenant_tx_for_actor};

pub(crate) use super::sse_emitter::SseEmitter;

pub(crate) const MAX_KB_TOOL_CALLS: usize = 6;
const MAX_AGENT_STEPS: usize = 7;
/// The most text one `kb_read` asks for.
const MAX_READ_CHARS: u32 = 12_000;

pub(crate) use super::kb_tool_schemas::{is_kb_tool, kb_tool_definitions};

#[derive(Debug, Default)]
struct PendingToolCall {
    id: String,
    name: String,
    arguments: String,
}

pub(crate) struct AgenticLoopContext<'a> {
    pub allow_storyboard_completion: bool,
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

/// A document one of the tools works on.
#[derive(sqlx::FromRow)]
struct ScopedDocument {
    id: Uuid,
    kb_id: Uuid,
    title: String,
    filename: String,
    content_text: String,
    page_count: i32,
    external_doc_id: Option<String>,
}

impl ScopedDocument {
    fn local(&self) -> LocalDocument<'_> {
        LocalDocument {
            id: self.id,
            content: &self.content_text,
            page_count: self.page_count,
        }
    }

    fn cite(self, snippet: String, page: i32) -> ChatCitationDto {
        ChatCitationDto {
            index: 0,
            doc_id: self.id,
            kb_id: self.kb_id,
            title: self.title,
            filename: self.filename,
            snippet,
            page,
            score: 1.0,
            evidence_id: None,
            available: true,
        }
    }
}

/// Resolves the ids a model named (ours or the service's) strictly within `scope`. Whatever is
/// outside it is left out.
async fn scoped_documents(
    state: &AppState,
    actor: &ActorRef,
    scope: &AuthorizedKbScope,
    raw_ids: &[&str],
) -> Option<Vec<ScopedDocument>> {
    let named: Vec<&str> = raw_ids.iter().map(|id| id.trim()).collect();
    let ids: Vec<Uuid> = named
        .iter()
        .filter_map(|id| Uuid::parse_str(id).ok())
        .collect();
    let mut tx = tenant_tx_for_actor(state, actor).await.ok()?;
    let rows = sqlx::query_as(&format!(
        "SELECT id, kb_id, title, filename, content_text, page_count, external_doc_id \
         FROM kb_documents \
         WHERE tenant_id = $1 AND kb_id = ANY($2) AND (id = ANY($3) OR external_doc_id = ANY($4)) \
           AND {} ORDER BY id LIMIT 50",
        document_acl("$5")
    ))
    .bind(actor.tenant_id.as_uuid())
    .bind(scope.all_local_ids())
    .bind(&ids)
    .bind(&named)
    .bind(&scope.principals)
    .fetch_all(tx.conn())
    .await
    .ok()?;
    let _ = tx.commit().await;
    Some(rows)
}

async fn scoped_document(
    state: &AppState,
    actor: &ActorRef,
    scope: &AuthorizedKbScope,
    args: &Value,
) -> Result<ScopedDocument, ToolExecOutput> {
    let raw_id = args.get("documentId").and_then(Value::as_str).unwrap_or("");
    scoped_documents(state, actor, scope, &[raw_id])
        .await
        .and_then(|found| found.into_iter().next())
        .ok_or_else(|| tool_error("Document not found in scope", "document_not_in_scope"))
}

/// The part of a stored document that was asked for, as much of it as the model can be shown whole:
/// text cut off after the read would be skipped by its cursor.
fn read_for_model(
    document: &LocalDocument<'_>,
    selector: &ContentSelector,
    max_chars: Option<u32>,
) -> Result<RemoteContentResponse, LocalReadError> {
    // Room for the citation number that is added to the payload.
    const ROOM: usize = 100;
    let mut limit = max_chars.unwrap_or(MAX_READ_CHARS);
    loop {
        let content = read_local(document, selector, Some(limit))?;
        let size = serde_json::to_string(&content).map_or(0, |json| json.chars().count());
        if size + ROOM <= MAX_TOOL_OUTPUT_CHARS || limit <= MIN_READ_CHARS {
            return Ok(content);
        }
        limit = (limit / 4 * 3).max(MIN_READ_CHARS);
    }
}

/// A tool result that is itself one source, with the number to cite it by.
async fn cited(
    state: &AppState,
    principal: &Principal,
    citations: &[ChatCitationDto],
    cite: ChatCitationDto,
    kind: &str,
    summary: String,
    mut payload: Value,
) -> ToolExecOutput {
    let Numbered { shown, mut new } = number_citations(citations, vec![cite]);
    for cite in &mut new {
        cite.evidence_id = persist_tool_evidence(state, principal, cite, kind).await;
    }
    if let (Some(fields), Some(cite)) = (payload.as_object_mut(), shown.first()) {
        fields.insert("index".to_owned(), json!(cite.index));
    }
    ToolExecOutput {
        ok: true,
        summary,
        payload,
        new_citations: new,
    }
}

/// What the model and the person are told when the service cannot be used, be it away or because it
/// refuses our API key. Neither says anything about what the person may read.
fn kb_unavailable() -> ToolExecOutput {
    tool_error("Knowledge backend unavailable", "kb_unavailable")
}

/// What the model is told when `rantai-kb` has no such document or did not give it.
fn kb_refusal(error: &KnowledgeError) -> ToolExecOutput {
    match error {
        KnowledgeError::NotFound => tool_error("Document not found upstream", "document_not_found"),
        _ => kb_unavailable(),
    }
}

/// [`kb_refusal`] for a table. `other` is the answer when the request itself was at fault.
fn table_refusal(error: &KnowledgeError, other: ToolExecOutput) -> ToolExecOutput {
    match error {
        KnowledgeError::NotFound | KnowledgeError::Rejected | KnowledgeError::Decode => other,
        _ => kb_unavailable(),
    }
}

/// Runs one KB tool. `ceiling` is what the turn was allowed when it started; what it may read now is
/// worked out again for every call. `citations` are the sources the turn has so far.
pub(super) async fn execute_kb_tool(
    state: &AppState,
    actor: &ActorRef,
    ceiling: &AuthorizedKbScope,
    name: &str,
    args: &Value,
    citations: &[ChatCitationDto],
) -> ToolExecOutput {
    // Helpers below that still take a session principal get the background one (no session).
    let background = Principal::background(*actor);
    let principal = &background;
    let Ok(scope) = current_scope(state, actor, ceiling).await else {
        return tool_error("Knowledge access could not be checked", "kb_unavailable");
    };
    let scope = &scope;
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

            let named: Vec<&str> = match args.get("documentIds") {
                Some(Value::Array(ids)) => ids.iter().filter_map(Value::as_str).collect(),
                Some(Value::String(id)) => vec![id],
                _ => Vec::new(),
            };
            let mut documents = None;
            if !named.is_empty() {
                let Some(found) = scoped_documents(state, actor, scope, &named).await else {
                    return tool_error("Search failed", "kb_search_failed");
                };
                if found.is_empty() {
                    return ToolExecOutput {
                        ok: true,
                        summary: "0 matching documents in scope".to_owned(),
                        payload: json!({ "hits": [], "tables": [], "degrades": [] }),
                        new_citations: Vec::new(),
                    };
                }
                let only = found.into_iter().map(|document| SearchedDocument {
                    id: document.id,
                    external_id: document.external_doc_id,
                });
                documents = Some(only.collect());
            }

            match hybrid_kb_search(
                state,
                actor,
                scope,
                &HybridSearchOptions {
                    query: query.to_owned(),
                    limit: max_chunks,
                    max_per_document,
                    documents,
                    page_range,
                    section,
                    as_of,
                    include_history,
                },
            )
            .await
            {
                // "0 hits" would be taken for an answer.
                Ok(res) if res.is_refused && res.hits.is_empty() => kb_unavailable(),
                Ok(res) => {
                    let Numbered { shown: hits, new } = number_citations(citations, res.hits);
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
                        new_citations: new,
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
            let document = match scoped_document(state, actor, scope, args).await {
                Ok(document) => document,
                Err(refusal) => return refusal,
            };
            let doc_id = document.id;
            if let (Some(rkb), Some(ext)) = (
                state.rantai_kb.as_ref(),
                document.external_doc_id.as_deref(),
            ) {
                let (struct_res, tables_res) = tokio::join!(
                    rkb.get_document_structure(ext, &scope.principals),
                    rkb.list_tables(Some(ext), &scope.principals)
                );
                match struct_res {
                    // As in `kb_read`: our text stands in only for a service that is away.
                    Err(error) if error.is_unavailable() => {}
                    Err(error) => return kb_refusal(&error),
                    Ok(structure) => {
                        let structure = safe_structure(structure);
                        let tables = safe_tables(tables_res.unwrap_or_default());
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
            }
            let local = build_local_structure(&document.local(), &document.title);
            let summary = format!("{} sections (local)", local.sections.len());
            ToolExecOutput {
                ok: true,
                summary,
                payload: json!({ "documentId": doc_id, "structure": local, "tables": [] }),
                new_citations: Vec::new(),
            }
        }
        "kb_read" => {
            let document = match scoped_document(state, actor, scope, args).await {
                Ok(document) => document,
                Err(refusal) => return refusal,
            };
            // Arguments that cannot be understood are an error: without them this would read the
            // start of the document, and the model would take that for the part it asked for.
            let Ok(query) = serde_json::from_value::<KbContentQuery>(args.clone()) else {
                return tool_error("The part to read is not valid", "invalid_arguments");
            };
            let selector = query.selector();
            let max_chars = query
                .max_chars
                .map(|chars| chars.clamp(MIN_READ_CHARS, MAX_READ_CHARS));
            let remote = match (state.rantai_kb.as_ref(), &document.external_doc_id) {
                (Some(rkb), Some(ext)) => Some(
                    rkb.get_document_content(ext, &selector, max_chars, &scope.principals)
                        .await,
                ),
                _ => None,
            };
            let content = match remote {
                Some(Ok(content)) => safe_content(content),
                // The local row is a stale mirror, not an authorization source: it may only stand in
                // when upstream is unreachable, never when upstream refused our key (401, 403) or
                // said "this does not exist" (404).
                Some(Err(error)) if !error.is_unavailable() => return kb_refusal(&error),
                Some(Err(error)) => {
                    match read_for_model(&document.local(), &selector, max_chars) {
                        Ok(content) => content,
                        // Section ids and cursors of the service mean nothing in our copy.
                        Err(_) => return kb_refusal(&error),
                    }
                }
                None => match read_for_model(&document.local(), &selector, max_chars) {
                    Ok(content) => content,
                    Err(error) => return tool_error(error.message(), error.code()),
                },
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
            // A read is a `section` receipt: the quoted text is a slice of the document, not a chunk.
            cited(
                state,
                principal,
                citations,
                document.cite(snippet, page),
                "section",
                format!("Read {chars_read} chars (p.{page})"),
                serde_json::to_value(&content).unwrap_or_else(|_| json!({})),
            )
            .await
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
            let table = match rkb.get_table(table_id, &scope.principals).await {
                Ok(table) => table,
                Err(error) => {
                    return table_refusal(&error, tool_error("Table not found", "table_not_found"));
                }
            };
            let named = [table.document_id.as_str()];
            let found = scoped_documents(state, actor, scope, &named).await;
            let Some(document) = found.and_then(|found| found.into_iter().next()) else {
                return tool_error("Table outside authorized scope", "table_not_in_scope");
            };
            let normalized = normalize_table_query(&query, &table.header);
            match rkb
                .query_table(table_id, &normalized, &scope.principals)
                .await
            {
                Ok(result) => {
                    let result = safe_table_result(result);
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
                    cited(
                        state,
                        principal,
                        citations,
                        document.cite(snippet, 1),
                        "table_query",
                        summary,
                        serde_json::to_value(&result).unwrap_or_else(|_| json!({})),
                    )
                    .await
                }
                Err(error) => {
                    let other = tool_error("Table query failed", "table_query_failed");
                    table_refusal(&error, other)
                }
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
    let mut reply = String::new();
    // One stateful sanitizer for the whole turn (all steps): a delta split anywhere sanitizes
    // exactly as the whole answer would, and artifact source passes through unchanged.
    let mut sanitizer = StreamingImageSanitizer::new(&state.image_proxy_prefix);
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
    let mut budget = ToolBudget::default();
    let mut search = ToolSearch::defer(&mut request, ctx.mcp_tools);
    let mut memory = StagedMemory::default();
    let mut failed = false;
    let mut truncated = false;
    // A provider refusal withdraws the answer; it is not a run failure.
    let mut model_refused = false;
    let mut prism_draft_ordinals: Vec<i32> = Vec::new();

    'steps: for step in 0..MAX_AGENT_STEPS {
        if step > 0 {
            // A step that ended mid-artifact must not swallow this step's text: close the
            // element through the same guard/watch path as any delta, so the live stream and
            // the stored reply keep the same bytes.
            let closing = sanitizer.finish_step();
            if !closing.is_empty() {
                let text = guard.push(&closing);
                if !text.is_empty() {
                    reply.push_str(&text);
                    watch.push(&text);
                    emitter.emit(StreamEventKind::MessageDelta { text }).await;
                    if let Some(last) = parse_answer_artifacts(&reply).last() {
                        prism_draft_ordinals.push(last.ordinal);
                    }
                }
            }
        }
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
                    let safe = sanitizer.push(&part);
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
                    } else if error == LlmError::MaxTokens {
                        // Cut off at the output limit: keep the partial text, but no later step
                        // may build on it.
                        truncated = true;
                        failed = false;
                    } else {
                        // A cancellation the answer guard or the person asked for is not a failure.
                        failed = !watch.stops_writes() && !watch.stopped();
                    }
                    break;
                }
            }
        }
        total_input_tokens = total_input_tokens.saturating_add(step_in);
        total_output_tokens = total_output_tokens.saturating_add(step_out);

        if failed || truncated || pending.is_empty() || watch.stopped() {
            break;
        }

        let calls: Vec<PendingToolCall> = pending.into_values().collect();
        // §4.3 "Limit": a write tool must not start once the answer has been flagged. KB tools
        // only read, so they still run and the turn can still finish with a grounded answer.
        if calls.iter().any(|call| {
            !is_kb_tool(&call.name)
                && !crate::routes_assets::search::is_asset_tool(&call.name)
                && call.name != FIND_TOOLS
        }) && watch.stops_writes()
        {
            break;
        }
        let any_supported = calls.iter().any(|c| {
            is_kb_tool(&c.name)
                || search.answers(&c.name)
                || (is_memory_tool(&c.name) && ctx.memory_policy.is_some())
                || crate::routes_image_generation::tools::is_image_tool(&c.name)
                || crate::routes_assets::search::is_asset_tool(&c.name)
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
                        "arguments": transcript_arguments(ctx.policy, &c.arguments),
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
            if watch.stopped() {
                break 'steps;
            }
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
                mask_search_args(rules, &call.name, &mut parsed_args);
            }
            let ToolRun {
                exec,
                canonical_name,
                approval_request,
            } = if let Some(found) = search.answer(&mut request.tools, &call.name, &parsed_args) {
                found
            } else {
                run_tool_call(
                    state,
                    actor,
                    ctx,
                    &call.name,
                    &parsed_args,
                    &mut budget,
                    &mut memory,
                    &citations,
                    &watch.stop,
                )
                .await
            };

            let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            // Looking a tool up is not using one, so evals and the answer's record leave it out.
            if canonical_name != FIND_TOOLS {
                tools_called.push(canonical_name);
            }
            if ctx.cite_sources {
                citations.extend(exec.new_citations);
            }
            let image_proposal =
                crate::routes_image_generation::tools::image_proposal_event(&exec.payload);
            emitter
                .emit(StreamEventKind::ToolResult {
                    call_id: call.id.clone(),
                    name: Some(call.name.clone()),
                    summary: Some(exec.summary),
                    ok: Some(exec.ok),
                    elapsed_ms: Some(elapsed_ms),
                    approval_request,
                    image_proposal,
                })
                .await;
            request.messages.push(json!({
                "role": "tool",
                "tool_call_id": call.id,
                "name": call.name,
                "content": truncate_json_for_model(&exec.payload),
            }));
        }

        if budget.kb >= MAX_KB_TOOL_CALLS {
            request.tools.retain(|t| {
                !t.pointer("/function/name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| {
                        is_kb_tool(name)
                            || is_memory_tool(name)
                            || crate::routes_assets::search::is_asset_tool(name)
                    })
            });
        }
        if budget.total >= MAX_TOTAL_TOOL_CALLS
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

    // The sanitizer's held tail is still model text: mask and watch it like every other delta
    // before the masker's own held tail is flushed into the reply.
    let tail = sanitizer.flush();
    if !tail.is_empty() {
        let text = guard.push(&tail);
        if !text.is_empty() {
            reply.push_str(&text);
            watch.push(&text);
            emitter.emit(StreamEventKind::MessageDelta { text }).await;
        }
    }
    guard.flush(&mut reply, emitter).await;
    let storyboard_completion = ctx.allow_storyboard_completion
        && !failed
        && !truncated
        && !model_refused
        && !watch.cancel.is_cancelled()
        && !watch.stopped()
        && !watch.stops_writes()
        && super::storyboard_completion::promised(&reply)
        && guard.verdict(&reply).0.retraction_reason().is_none()
        && crate::routes_prisms_billing::motion_gate::effective_switches(actor.tenant_id).authoring;
    if storyboard_completion {
        let extra = super::storyboard_completion::complete(
            state,
            actor,
            client,
            request,
            watch.cancel.clone(),
            crate::routes_assets::motion::MotionTurnScope {
                run_id: Some(ctx.run_id),
                chat_id: ctx.session_id,
                message_id: None,
            },
        )
        .await;
        total_input_tokens = total_input_tokens.saturating_add(extra.input);
        total_output_tokens = total_output_tokens.saturating_add(extra.output);
        match extra.result {
            Ok(tag) if !watch.cancel.is_cancelled() => {
                let mut text = guard.push(&agents_memory::sanitize_markdown_images(
                    &tag,
                    &state.image_proxy_prefix,
                ));
                text.push_str(&guard.finish());
                reply.push_str(&text);
                watch.push(&text);
                emitter.emit(StreamEventKind::MessageDelta { text }).await;
            }
            Err(LlmError::Refused) => model_refused = true,
            _ => failed = !watch.stopped() && !watch.stops_writes(),
        }
    }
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
        truncated,
        prism_draft_ordinals,
        storyboard_completion,
        answer,
        pii_output,
        memory,
    }
}
