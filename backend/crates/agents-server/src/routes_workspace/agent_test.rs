//! Ephemeral live-draft test sandbox for Agent authors (`POST /v1/agents/{id}/test`).
//!
//! Runs with Edit authorization against either the saved draft row or caller-supplied unsaved
//! `draftOverride` fields, with real Knowledge Base retrieval & citations enabled (never crippled
//! by Incognito) while leaving `chat_sessions`, Recents, and user memories completely untouched.

use std::convert::Infallible;

use agents_db::rbac::AccessLevel;
use agents_kernel::{ApiError, ErrorCode, RunId};
use agents_llm::client::{Cancel, LlmDelta};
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

use super::chat_context::{AgentConfig, PromptInputs, build_system_prompt};
use super::chat_grounding::{
    LoadedAttachmentMeta, fetch_attachment_vision_parts, load_attachment_metadata, load_chat_tools,
    load_user_context,
};
use super::chat_replies::{build_llm_request, resolve_model_for_turn};
use super::common::{ApiResult, envelope_for, frame, internal, sse_stream_response};
use crate::AppState;
use crate::http::request_id;
use crate::routes_kb_mcp::retrieval::search_documents;
use crate::routes_prisms_billing::default_agents::DEFAULT_KNOWLEDGE_CHAT_PURPOSE;
use crate::routes_prisms_billing::shared::{authenticate, authorize, resource_request, tenant_tx};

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

        // Short read-only transaction: authorize Edit access, load draft + overrides, run KB
        // retrieval & attachment metadata lookup, then commit BEFORE S3 / LLM I/O.
        let (system_prompt, citations, tools, visual_refs, model_req, attachments_empty) = {
            let mut tx = tenant_tx(&state, &principal).await?;
            let auth_req = resource_request(
                principal.user_id,
                "agents",
                "agent",
                id,
                "edit",
                AccessLevel::Edit,
            );
            authorize(&mut tx, &auth_req, ErrorCode::NotFound).await?;

            let row: DraftAgentRow = sqlx::query_as(
                "SELECT intended_purpose, system_prompt, model_id, kb_ids, tool_ids, \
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
                agent_version_id: Uuid::nil(),
                intended_purpose: row.intended_purpose,
                system_prompt: ov
                    .and_then(|o| o.system_prompt.clone())
                    .unwrap_or(row.system_prompt),
                model_id: ov.and_then(|o| o.model_id.clone()).unwrap_or(row.model_id),
                kb_ids: ov.and_then(|o| o.kb_ids.clone()).unwrap_or(row.kb_ids),
                tool_ids: ov.and_then(|o| o.tool_ids.clone()).unwrap_or(row.tool_ids),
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
            let sources = if is_knowledge_chat || !agent.kb_ids.is_empty() {
                let query: String = body.content.trim().chars().take(1000).collect();
                search_documents(&mut tx, principal.user_id, &query, &agent.kb_ids, 5).await?
            } else {
                Vec::new()
            };
            let user_ctx =
                load_user_context(&mut tx, principal.user_id, None, agent.memory_enabled).await?;
            let meta = match body.attachment_ids.as_deref() {
                Some(file_ids) if !file_ids.is_empty() => {
                    load_attachment_metadata(&mut tx, principal.user_id, file_ids).await?
                }
                _ => LoadedAttachmentMeta::default(),
            };
            let tools = load_chat_tools(&mut tx, principal.user_id, &agent.tool_ids).await?;
            let cite_sources = agent.cite_sources;
            let prompt = build_system_prompt(&PromptInputs {
                agent: Some(&agent),
                user_ctx: &user_ctx,
                project_name: "",
                instructions: "",
                design_system: None,
                attached_prisms: None,
                attached_files: meta.text_block.as_deref(),
                sources: &sources,
                cite_sources,
                is_knowledge_chat,
            });
            tx.commit().await.map_err(|_| internal())?;
            (
                prompt,
                if cite_sources { sources } else { Vec::new() },
                tools,
                meta.visual_refs,
                agent.model_id,
                meta.dtos.is_empty(),
            )
        };

        if body.content.trim().is_empty() && attachments_empty {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }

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
        let (tx, rx) = mpsc::channel::<Result<String, Infallible>>(64);
        let content = body.content;
        let state_clone = state.clone();
        tokio::spawn(async move {
            let mut seq = 0_u64;
            let emit = |seq: &mut u64, kind: StreamEventKind| {
                let env = envelope_for(run_id, *seq, kind);
                *seq = seq.saturating_add(1);
                frame(&env)
            };
            let _ = tx.send(Ok(emit(&mut seq, StreamEventKind::RunStarted))).await;

            let mut failed = false;
            match build_llm_request(
                &state_clone,
                &content,
                &model,
                &system_prompt,
                &history,
                &tools,
                &vision_parts,
            ) {
                Some((client, llm_request, _)) => {
                    let mut stream = client.stream(llm_request, Cancel::never());
                    while let Some(delta) = stream.next_delta().await {
                        match delta {
                            Ok(LlmDelta::Text(part)) => {
                                let safe = sanitize_markdown_images(
                                    &part,
                                    &state_clone.image_proxy_prefix,
                                );
                                if !safe.is_empty()
                                    && tx
                                        .send(Ok(emit(
                                            &mut seq,
                                            StreamEventKind::MessageDelta { text: safe },
                                        )))
                                        .await
                                        .is_err()
                                {
                                    break;
                                }
                            }
                            Ok(LlmDelta::Done) => break,
                            Ok(LlmDelta::Usage(_) | LlmDelta::ToolCallDelta(_)) => {}
                            Err(_) => {
                                failed = true;
                                break;
                            }
                        }
                    }
                }
                None => {
                    let marker = if citations.is_empty() { "" } else { " [1]" };
                    let reply = sanitize_markdown_images(
                        &format!("Echo: {content}{marker}"),
                        &state_clone.image_proxy_prefix,
                    );
                    let _ = tx
                        .send(Ok(emit(&mut seq, StreamEventKind::MessageDelta { text: reply })))
                        .await;
                }
            }

            if !citations.is_empty()
                && let Ok(values) = citations
                    .iter()
                    .map(serde_json::to_value)
                    .collect::<Result<Vec<_>, _>>()
            {
                let _ = tx
                    .send(Ok(emit(
                        &mut seq,
                        StreamEventKind::Citations { citations: values },
                    )))
                    .await;
            }
            let terminal = if failed {
                StreamEventKind::RunFailed {
                    reason: "preview model failure".to_owned(),
                }
            } else {
                StreamEventKind::RunCompleted
            };
            let _ = tx.send(Ok(emit(&mut seq, terminal))).await;
        });

        Ok(sse_stream_response(rx, run_id))
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&req_id))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(test_agent))
}
