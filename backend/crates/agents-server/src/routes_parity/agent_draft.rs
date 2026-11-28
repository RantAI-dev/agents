//! AI-assisted agent draft builder with a deterministic local-echo fallback.

use agents_egress::EgressPolicy;
use agents_kernel::{ApiError, ErrorCode};
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmRequest};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use utoipa_axum::{router::OpenApiRouter, routes};

use super::dto::{AgentDraftPayload, DraftAgentRequest, DraftAgentResponse};
use crate::AppState;
use crate::http::request_id;
use crate::routes_prisms_billing::shared::{authenticate, tenant_tx};
use crate::routes_workspace::common::ApiResult;

const SYSTEM_PROMPT: &str = "You configure AI agents. Respond with ONLY one JSON object and no \
 markdown or commentary. Required fields: name (string), description (string), systemPrompt \
 (string), modelId (string), answerLength (one of short, balanced, thorough), citeSources \
 (boolean), onlyFromSources (boolean), openingQuestions (array of up to 4 strings), summary \
 (one short sentence). Never include any other key.";

fn is_loopback(base_url: &str) -> bool {
    let authority = base_url
        .strip_prefix("http://")
        .or_else(|| base_url.strip_prefix("https://"))
        .unwrap_or(base_url);
    let authority = authority.split('/').next().unwrap_or(authority);
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn trimmed(value: Option<String>, fallback: String, max: usize) -> String {
    value
        .map(|value| -> String { value.trim().chars().take(max).collect() })
        .filter(|value| !value.is_empty())
        .unwrap_or(fallback)
}

fn local_draft(
    prompt: &str,
    current: Option<&AgentDraftPayload>,
    default_model: &str,
) -> AgentDraftPayload {
    let brief: String = prompt.trim().chars().take(4000).collect();
    let label: String = brief.chars().take(48).collect();
    let answer_length = current
        .map(|draft| draft.answer_length.as_str())
        .filter(|value| matches!(*value, "short" | "balanced" | "thorough"))
        .unwrap_or("balanced")
        .to_owned();
    AgentDraftPayload {
        name: trimmed(
            current.map(|draft| draft.name.clone()),
            format!("Agent: {label}"),
            200,
        ),
        description: trimmed(
            current.map(|draft| draft.description.clone()),
            format!("Assistant built from the brief: {label}"),
            2000,
        ),
        system_prompt: trimmed(
            current.map(|draft| draft.system_prompt.clone()),
            format!(
                "You are a helpful AI agent. Follow this brief strictly: {brief}\n\
                 Answer accurately and cite supporting sources when available."
            ),
            20_000,
        ),
        model_id: trimmed(
            current.map(|draft| draft.model_id.clone()),
            default_model.to_owned(),
            120,
        ),
        answer_length,
        cite_sources: current.is_none_or(|draft| draft.cite_sources),
        only_from_sources: current.is_some_and(|draft| draft.only_from_sources),
        opening_questions: current
            .filter(|draft| !draft.opening_questions.is_empty())
            .map(|draft| draft.opening_questions.clone())
            .unwrap_or_else(|| {
                vec![
                    "What would you like me to help with?".to_owned(),
                    "Which sources should I use?".to_owned(),
                ]
            }),
    }
}

fn clean_json(text: &str) -> &str {
    let text = text.trim();
    let text = text.strip_prefix("```json").unwrap_or(text);
    let text = text.strip_prefix("```").unwrap_or(text);
    text.strip_suffix("```").unwrap_or(text).trim()
}

fn parse_draft(text: &str, fallback: &AgentDraftPayload) -> Option<(AgentDraftPayload, String)> {
    let value: Value = serde_json::from_str(clean_json(text)).ok()?;
    let object = value.as_object()?;
    let text_field = |key: &str, default: &str| -> String {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(|value| value.trim().chars().take(20_000).collect())
            .filter(|value: &String| !value.is_empty())
            .unwrap_or_else(|| default.to_owned())
    };
    let length = text_field("answerLength", &fallback.answer_length);
    let answer_length = if matches!(length.as_str(), "short" | "balanced" | "thorough") {
        length
    } else {
        fallback.answer_length.clone()
    };
    let opening_questions = object
        .get("openingQuestions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .take(4)
                .map(|item| item.trim().chars().take(300).collect())
                .collect::<Vec<String>>()
        })
        .filter(|items| !items.is_empty())
        .unwrap_or_else(|| fallback.opening_questions.clone());
    let draft = AgentDraftPayload {
        name: text_field("name", &fallback.name)
            .chars()
            .take(200)
            .collect(),
        description: text_field("description", &fallback.description),
        system_prompt: text_field("systemPrompt", &fallback.system_prompt),
        model_id: text_field("modelId", &fallback.model_id)
            .chars()
            .take(120)
            .collect(),
        answer_length,
        cite_sources: object
            .get("citeSources")
            .and_then(Value::as_bool)
            .unwrap_or(fallback.cite_sources),
        only_from_sources: object
            .get("onlyFromSources")
            .and_then(Value::as_bool)
            .unwrap_or(fallback.only_from_sources),
        opening_questions,
    };
    let summary = text_field(
        "summary",
        "Generated a structured agent draft from the prompt.",
    );
    Some((draft, summary))
}

async fn llm_draft(
    state: &AppState,
    prompt: &str,
    current: Option<&AgentDraftPayload>,
    fallback: &AgentDraftPayload,
) -> Option<(AgentDraftPayload, String)> {
    let base_url = state.llm_base_url.as_deref()?;
    let mut builder = LlmClient::builder().deadlines(state.llm_deadlines);
    builder = if is_loopback(base_url) {
        builder.allow_loopback_for_tests()
    } else {
        builder.egress_policy(EgressPolicy::default())
    };
    let client = builder.build();
    let mut request = LlmRequest::new(
        "openai-compatible",
        state.llm_default_model.as_ref(),
        base_url,
        state.llm_api_key.as_deref().unwrap_or(""),
    );
    let existing = serde_json::to_string(&current).unwrap_or_else(|_| "null".to_owned());
    request
        .messages
        .push(json!({"role": "system", "content": SYSTEM_PROMPT}));
    request.messages.push(json!({
        "role": "user",
        "content": format!("Brief: {prompt}\nCurrent draft (or null): {existing}")
    }));
    let mut stream = client.stream(request, Cancel::never());
    let mut text = String::new();
    while let Some(delta) = stream.next_delta().await {
        match delta {
            Ok(LlmDelta::Done) => break,
            Ok(LlmDelta::Text(part)) => text.push_str(&part),
            Ok(LlmDelta::Usage(_) | LlmDelta::ToolCallDelta(_)) => {}
            Err(_) => return None,
        }
    }
    parse_draft(&text, fallback)
}

#[utoipa::path(
    post, path = "/v1/agents/draft", tag = "agents",
    security(("cookieAuth" = []), ("bearerAuth" = [])),
    request_body = DraftAgentRequest,
    responses(
        (status = 200, description = "Structured draft (LLM or local fallback)", body = DraftAgentResponse),
        (status = 400, description = "Empty or oversized prompt"),
        (status = 401)
    )
)]
async fn draft_agent(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Json(body): Json<DraftAgentRequest>,
) -> Response {
    let result: ApiResult = async {
        let principal = authenticate(&state, &method, &uri, &headers).await?;
        if body.prompt.trim().is_empty() || body.prompt.chars().count() > 10_000 {
            return Err(ApiError::new(ErrorCode::InvalidRequest));
        }
        let tx = tenant_tx(&state, &principal).await?;
        let fallback = local_draft(
            &body.prompt,
            body.current_draft.as_ref(),
            &state.llm_default_model,
        );
        let (draft, summary, used_llm) =
            match llm_draft(&state, &body.prompt, body.current_draft.as_ref(), &fallback).await {
                Some((draft, summary)) => (draft, summary, true),
                None => (
                    fallback,
                    "Generated a structured draft locally from the prompt.".to_owned(),
                    false,
                ),
            };
        tx.commit()
            .await
            .map_err(|_| ApiError::new(ErrorCode::Internal))?;
        Ok(Json(DraftAgentResponse {
            draft,
            summary,
            used_llm,
        })
        .into_response())
    }
    .await;
    result.unwrap_or_else(|err| err.into_response(&request_id::current()))
}

pub(super) fn router() -> OpenApiRouter<AppState> {
    OpenApiRouter::new().routes(routes!(draft_agent))
}
