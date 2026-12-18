//! Ephemeral live-draft test sandbox for Agent authors (`POST /v1/agents/{id}/test`).
//!
//! Runs with Edit authorization against either the saved draft row or caller-supplied unsaved
//! `draftOverride` fields, with real Knowledge Base retrieval & citations enabled (never crippled
//! by Incognito) while leaving `chat_sessions`, Recents, and user memories completely untouched.

use agents_kb::KbScope;
use agents_kernel::{ApiError, ErrorCode, RunId};
use agents_memory::sanitize_markdown_images;
use agents_runtime::stream::StreamEventKind;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, Uri};
use axum::response::Response;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::answer_outcome::RunAnswer;
use super::chat_context::{
    AgentConfig, PromptInputs, append_sources_to_prompt, build_system_prompt_with_revs,
};
use super::chat_grounding::{
    LoadedAttachmentMeta, fetch_attachment_vision_parts, load_attachment_metadata,
    load_user_context,
};
use super::chat_guard::{OutputGuard, PII_INPUT_REASON, compiled_policy, scan_input};
use super::chat_replies::{build_llm_request, resolve_model_for_turn};
use super::citation_access::settled_for_display;
use super::common::{ApiResult, internal, sse_stream_response};
use super::kb_tools::{AgenticLoopContext, SseEmitter, kb_tool_definitions, run_agentic_llm_loop};
use super::mcp_dispatch::{
    AuthorizedBoundPipeline, AuthorizedMcpTool, load_authorized_bound_pipelines, load_mcp_runtime,
};
use super::output_guard::AnswerWatch;
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::agent_binding::AgentBindings;
use crate::routes_kb_mcp::hybrid_search::{HybridSearchOptions, hybrid_kb_search};
use crate::routes_kb_mcp::mcp_skills::render_mcp_skills_block;
use crate::routes_kb_mcp::retrieval::resolve_authorized_kb_scope;
use crate::routes_kb_mcp::workspace_features::{WorkspaceFeature, require_member_feature};
use crate::routes_prisms_billing::default_agents::DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
use crate::routes_prisms_billing::shared::{authenticate, authorize_agent_write, tenant_tx};

const MAX_TEST_HISTORY_TURNS: usize = 24;

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TestHistoryTurn {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentDraftOverride {
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub kb_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub tool_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub pipeline_ids: Option<Vec<Uuid>>,
    #[serde(default)]
    pub cite_sources: Option<bool>,
    #[serde(default)]
    pub only_from_sources: Option<bool>,
    #[serde(default)]
    pub memory_enabled: Option<bool>,
    #[serde(default)]
    pub answer_length: Option<String>,
    #[serde(default)]
    pub refused_topics: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TestAgentRequest {
    pub content: String,
    #[serde(default)]
    pub history: Vec<TestHistoryTurn>,
    #[serde(default)]
    pub draft_override: Option<AgentDraftOverride>,
    #[serde(default)]
    pub attachment_ids: Option<Vec<Uuid>>,
}

#[derive(sqlx::FromRow)]
struct DraftAgentRow {
    intended_purpose: String,
    system_prompt: String,
    model_id: String,
    kb_ids: Vec<Uuid>,
    tool_ids: Vec<Uuid>,
    pipeline_ids: Vec<Uuid>,
    cite_sources: bool,
    only_from_sources: bool,
    memory_enabled: bool,
    answer_length: String,
    refused_topics: String,
}

fn valid_answer_length(value: &str) -> bool {
    matches!(value, "short" | "balanced" | "thorough")
}

#[utoipa::path(
    post,
    path = "/v1/agents/{id}/test",
    tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    params(("id" = Uuid, Path, description = "Agent UUID v7")),
    request_body = TestAgentRequest,
    responses(
        (status = 200, description = "Ephemeral SSE preview stream (delta, citations, done)", body = String),
        (status = 400, description = "Empty message or invalid override"),
        (status = 401, description = "Authentication required"),
        (status = 404, description = "Agent not found or caller lacks edit access")
    )
)]
async fn test_agent(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<TestAgentRequest>,
) -> Response {
    let req_id = request_id::current();
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        let has_attachment_ids = body
            .attachment_ids
            .as_deref()
            .is_some_and(|ids| !ids.is_empty());
        if (body.content.trim().is_empty() && !has_attachment_ids) || body.content.contains('\0') {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        if let Some(ov) = body.draft_override.as_ref()
            && let Some(len) = ov.answer_length.as_deref()
            && !valid_answer_length(len)
        {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        // A test runs under the same personal-data rules as a chat with the published agent. They are
        // read and compiled first, because saved memory is masked while the prompt is built below.
        let ai_policy = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let ai_policy = agents_db::ai_policy::AiPolicyStore::get(&mut tx)
                .await
                .map_err(|_| internal())?;
            tx.commit().await.map_err(|_| internal())?;
            ai_policy
        };
        let policy = compiled_policy(&state, principal.tenant_id, &ai_policy)
            .map_err(|()| internal())?;

        // Short read-only transaction: authorize View and Edit access, load draft + overrides, resolve
        // authorized KB scope & attachment metadata, then commit BEFORE S3 / rantai-kb / LLM I/O.
        let (
            mut system_prompt,
            prompt_revs,
            kb_scope,
            mcp_tools,
            bound_pipelines,
            cite_sources,
            tools,
            visual_refs,
            model_req,
            attachments_empty,
        ) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            require_member_feature(&mut tx, principal.user_id, WorkspaceFeature::Agents)
                .await?;
            authorize_agent_write(&mut tx, principal.user_id, id).await?;

            let bindings = AgentBindings::read(&mut tx, Some(id)).await?;
            let row: DraftAgentRow = sqlx::query_as(
                "SELECT intended_purpose, system_prompt, model_id, kb_ids, tool_ids, pipeline_ids, \
                        cite_sources, only_from_sources, memory_enabled, answer_length, refused_topics \
                 FROM agents WHERE id = $1 AND deleted_at IS NULL",
            )
            .bind(id)
            .fetch_optional(tx.conn())
            .await
            .map_err(|_| internal())?
            .ok_or_else(|| ApiError::new(ErrorCode::NotFound))?;

            let ov = body.draft_override.as_ref();
            let agent = AgentConfig {
                agent_id: id,
                tenant_id: principal.tenant_id.as_uuid(),
                agent_version_id: Uuid::nil(),
                intended_purpose: row.intended_purpose,
                system_prompt: ov
                    .and_then(|o| o.system_prompt.clone())
                    .unwrap_or(row.system_prompt),
                model_id: ov.and_then(|o| o.model_id.clone()).unwrap_or(row.model_id),
                kb_ids: ov.and_then(|o| o.kb_ids.clone()).unwrap_or(row.kb_ids),
                tool_ids: ov.and_then(|o| o.tool_ids.clone()).unwrap_or(row.tool_ids),
                pipeline_ids: ov
                    .and_then(|o| o.pipeline_ids.clone())
                    .unwrap_or(row.pipeline_ids),
                cite_sources: ov.and_then(|o| o.cite_sources).unwrap_or(row.cite_sources),
                only_from_sources: ov
                    .and_then(|o| o.only_from_sources)
                    .unwrap_or(row.only_from_sources),
                memory_enabled: ov
                    .and_then(|o| o.memory_enabled)
                    .unwrap_or(row.memory_enabled),
                answer_length: ov
                    .and_then(|o| o.answer_length.clone())
                    .unwrap_or(row.answer_length),
                refused_topics: ov
                    .and_then(|o| o.refused_topics.clone())
                    .unwrap_or(row.refused_topics),
            };

            let is_knowledge_chat = agent.intended_purpose == DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
            let kb_scope_req = KbScope::narrow(&agent.kb_ids, None, is_knowledge_chat);
            let kb_scope = resolve_authorized_kb_scope(&mut tx, principal.user_id, &kb_scope_req).await?;
            let mut user_ctx = load_user_context(
                &mut tx,
                principal.user_id,
                None,
                true,
                false,
                agent.memory_enabled,
                true,
            )
            .await?;
            user_ctx.mask_memory(&policy);
            let meta = match body.attachment_ids.as_deref() {
                Some(file_ids) if !file_ids.is_empty() => {
                    load_attachment_metadata(&mut tx, principal.user_id, file_ids).await?
                }
                _ => LoadedAttachmentMeta::default(),
            };
            let mcp_runtime = load_mcp_runtime(
                &mut tx,
                principal.user_id,
                &bindings,
                &agent.tool_ids,
            )
            .await?;
            let mcp_tools = mcp_runtime.tools;
            let mcp_skills = render_mcp_skills_block(&mcp_runtime.skills);
            let bound_pipelines =
                load_authorized_bound_pipelines(&mut tx, principal.user_id, &agent.pipeline_ids)
                    .await?;
            let mut tools: Vec<serde_json::Value> =
                mcp_tools.iter().map(AuthorizedMcpTool::to_openai_tool).collect();
            tools.extend(
                bound_pipelines
                    .iter()
                    .map(AuthorizedBoundPipeline::to_openai_tool),
            );
            let has_kb_tools = !kb_scope.is_empty();
            if has_kb_tools {
                tools.extend(kb_tool_definitions());
            }
            let cite_sources = agent.cite_sources;
            let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
            let built = build_system_prompt_with_revs(&PromptInputs {
                agent: Some(&agent),
                org_instructions: &ai_policy.policy.instructions.text,
                org_canvas_style: ai_policy
                    .policy
                    .defaults
                    .art_direction
                    .as_ref()
                    .map(|override_| override_.text.as_str()),
                user_ctx: &user_ctx,
                project_name: "",
                instructions: "",
                project_files: None,
                design_system: None,
                attached_prisms: None,
                attached_files: meta.text_block.as_deref(),
                mcp_skills: mcp_skills.as_deref(),
                sources: &[],
                cite_sources,
                is_knowledge_chat,
                has_kb_tools,
                prisms_enabled: user_ctx.prefs.prisms,
                today: &today,
            });
            tx.commit().await.map_err(|_| internal())?;
            (
                built.text,
                built.prompt_revs,
                kb_scope,
                mcp_tools,
                bound_pipelines,
                cite_sources,
                tools,
                meta.visual_refs,
                agent.model_id,
                meta.dtos.is_empty(),
            )
        };

        if body.content.trim().is_empty() && attachments_empty {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

        let input = scan_input(&policy, &body.content);

        // Run hybrid KB pre-search and attachment vision fetch strictly OUTSIDE TenantTx.
        let initial_citations = if !input.blocked
            && !kb_scope.is_empty()
            && !body.content.trim().is_empty()
        {
            let query: String = input.masked.trim().chars().take(1000).collect();
            let search = hybrid_kb_search(
                &state,
                &principal.actor(),
                &kb_scope,
                &HybridSearchOptions {
                    query,
                    limit: 5,
                    ..HybridSearchOptions::default()
                },
            )
            .await?;
            append_sources_to_prompt(&mut system_prompt, &search.hits, cite_sources);
            if cite_sources { search.hits } else { Vec::new() }
        } else {
            Vec::new()
        };

        let vision_parts = if visual_refs.is_empty() {
            Vec::new()
        } else {
            fetch_attachment_vision_parts(&state.storage, &visual_refs).await?
        };
        let model = resolve_model_for_turn(&state, Some(model_req.as_str()), !vision_parts.is_empty());
        let history: Vec<(String, String)> = body
            .history
            .into_iter()
            .filter(|t| matches!(t.role.as_str(), "user" | "assistant") && !t.content.contains('\0'))
            .rev()
            .take(MAX_TEST_HISTORY_TURNS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|t| (t.role, t.content))
            .collect();

        let run_id = RunId::new();
        let (tx, rx) = mpsc::unbounded_channel();
        let content = body.content;
        let state_clone = state.clone();
        tokio::spawn(async move {
            let mut emitter = SseEmitter::new(run_id, tx);
            // The composed prompt's provenance rides the first event (§3), so a test answer can
            // be traced to the exact prompt revisions that produced it.
            emitter
                .emit(StreamEventKind::RunStarted {
                    prompt_revs: Some(prompt_revs),
                })
                .await;

            if input.blocked {
                emitter
                    .emit_outcome(&RunAnswer::from_retraction(Some(
                        PII_INPUT_REASON.to_owned(),
                    )))
                    .await;
                emitter.emit(StreamEventKind::completed_without_messages()).await;
                return;
            }

            let mut failed = false;
            let mut truncated = false;
            let mut final_citations = initial_citations;
            let answer = match build_llm_request(
                &state_clone,
                &input.masked,
                &model,
                &system_prompt,
                &history,
                &tools,
                &vision_parts,
                Some(&policy),
            ) {
                Some((client, llm_request, _)) => {
                    let loop_ctx = AgenticLoopContext {
                        kb_scope: &kb_scope,
                        allow_storyboard_completion: false,
                        mcp_tools: &mcp_tools,
                        bound_pipelines: &bound_pipelines,
                        memory_policy: None,
                        session_id: None,
                        cite_sources,
                        record_telemetry: false,
                        agent_id: Some(id),
                        agent_version_id: None,
                        run_id: run_id.as_uuid(),
                        policy: Some(&policy),
                    };
                    let turn = run_agentic_llm_loop(
                        &state_clone,
                        &principal.actor(),
                        &client,
                        llm_request,
                        &loop_ctx,
                        final_citations,
                        &mut emitter,
                        AnswerWatch::off(),
                    )
                    .await;
                    final_citations = turn.citations;
                    failed = turn.failed;
                    truncated = turn.truncated;
                    turn.answer
                }
                None => {
                    let marker = if final_citations.is_empty() { "" } else { " [1]" };
                    let reply = sanitize_markdown_images(
                        &format!("Echo: {content}{marker}"),
                        &state_clone.image_proxy_prefix,
                    );
                    let (reply, answer, _) = OutputGuard::whole(&policy, &reply);
                    emitter
                        .emit(StreamEventKind::MessageDelta { text: reply })
                        .await;
                    answer
                }
            };
            emitter.emit_outcome(&answer).await;

            let shown =
                settled_for_display(&state_clone, &principal.actor(), &final_citations).await;
            if !shown.is_empty()
                && let Ok(values) = shown
                    .iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
            {
                emitter
                    .emit(StreamEventKind::Citations { citations: values })
                    .await;
            }
            let terminal = if truncated && !failed {
                StreamEventKind::RunTruncated {
                    user_message_id: None,
                    assistant_message_id: None,
                }
            } else if failed {
                StreamEventKind::RunFailed {
                    reason: "preview model failure".to_owned(),
                }
            } else {
                StreamEventKind::completed_without_messages()
            };
            emitter.emit(terminal).await;
        });

        Ok(sse_stream_response(rx, run_id))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(test_agent))
}
