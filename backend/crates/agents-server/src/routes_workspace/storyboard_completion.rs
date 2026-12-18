//! One tool-free completion for a chat answer that introduced a Motion storyboard and stopped.

use agents_auth::sessions::ActorRef;
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmError, LlmRequest};
use agents_prism::PrismKind;
use agents_prompts::{PromptId, prompt};
use agents_sandbox::artifact_tags::{next_tag, parse_answer_artifacts};
use serde_json::{Value, json};

use super::chat_context::ChatContext;
use super::common::PrismIntent;
use crate::AppState;
use crate::routes_assets::motion::MotionTurnScope;
use crate::routes_prisms_billing::motion_body::MOTION_JSON_BODY_LIMIT;
use crate::routes_prisms_billing::motion_storyboard_turn::validate_followup;

pub(super) fn eligible(chat: &ChatContext, brief: &str) -> bool {
    if !chat.prism_turn.enabled || chat.is_incognito || chat.request_context.focus_prism.is_some() {
        return false;
    }
    match &chat.request_context.prism_intent {
        Some(PrismIntent::Edit(_)) => return false,
        Some(PrismIntent::Create(intent)) if intent.kind.is_some() => {
            return intent.kind == Some(PrismKind::Motion);
        }
        _ => {}
    }
    let brief = brief.trim_start().to_lowercase();
    let mut words = brief
        .split(|c: char| !c.is_alphabetic())
        .filter(|word| !word.is_empty());
    // A video mentioned in a how-to question or a negative instruction isn't a creation request.
    let verb = words.find(|word| {
        !matches!(
            *word,
            "please" | "can" | "could" | "would" | "you" | "tolong" | "bisa" | "bantu"
        )
    });
    matches!(
        verb,
        Some(
            "create"
                | "make"
                | "build"
                | "produce"
                | "generate"
                | "design"
                | "buat"
                | "buatkan"
                | "bikin"
                | "bikinin"
        )
    ) && words.any(|word| {
        matches!(
            word,
            "motion" | "video" | "film" | "animation" | "animasi" | "storyboard"
        )
    })
}

pub(super) fn promised(reply: &str) -> bool {
    if reply.len() > 1024 || reply.contains(['?', '？', '`', '<']) {
        return false;
    }
    let text = reply.trim().to_lowercase().replace('’', "'");
    let Some((intro, rest)) = text.split_once("storyboard") else {
        return false;
    };
    let intro = intro.trim_start_matches('*');
    !intro.contains("how ")
        && !intro.contains("cara ")
        && ([
            "here's ",
            "here is ",
            "berikut ",
            "ini ",
            "i've prepared ",
            "i've drafted ",
            "i drafted ",
            "i created ",
            "i've created ",
        ]
        .iter()
        .any(|start| intro.starts_with(start))
            || rest.starts_with(" is ready"))
}

pub(super) struct Completion {
    pub result: Result<String, LlmError>,
    pub input: u64,
    pub output: u64,
}

// A recovery may supply only the missing checkpoint. In particular, it may never build a film.
async fn only_storyboard(
    state: &AppState,
    principal: &agents_auth::sessions::Principal,
    scope: MotionTurnScope,
    text: &str,
) -> Option<String> {
    let artifacts = parse_answer_artifacts(text);
    let [board] = artifacts.as_slice() else {
        return None;
    };
    if board.kind != PrismKind::Motion || !board.saveable {
        return None;
    }
    validate_followup(state, principal, scope, &board.body)
        .await
        .ok()?;
    let tag = next_tag(text, 0)?;
    text.get(tag.start..tag.end).map(|tag| format!("\n\n{tag}"))
}

pub(super) async fn complete(
    state: &AppState,
    actor: &ActorRef,
    client: &LlmClient,
    mut request: LlmRequest,
    cancel: Cancel,
    scope: MotionTurnScope,
) -> Completion {
    let principal = agents_auth::sessions::Principal::background(*actor);
    request.tools.clear();
    // The last tool step may have closed XML output along with tool calling.
    if request.messages.last().is_some_and(|last| {
        last.get("role").and_then(Value::as_str) == Some("system")
            && last.get("content").and_then(Value::as_str) == Some(prompt(PromptId::ToolLoop).text)
    }) {
        request.messages.pop();
    }
    request.messages.push(json!({
        "role": "system",
        "content": prompt(PromptId::PrismMotionStoryboardComplete).text
    }));
    let mut stream = client.stream(request.without_thinking(), cancel);
    let mut text = String::new();
    let (mut input, mut output) = (0, 0);
    let result = loop {
        match stream.next_delta().await {
            Some(Ok(LlmDelta::Text(part))) => {
                if text.len().saturating_add(part.len()) > MOTION_JSON_BODY_LIMIT {
                    break Err(LlmError::MaxTokens);
                }
                text.push_str(&part);
            }
            Some(Ok(LlmDelta::Usage(usage))) => {
                input = usage.input_tokens;
                output = usage.output_tokens;
            }
            Some(Ok(LlmDelta::Done)) => {
                break only_storyboard(state, &principal, scope, &text)
                    .await
                    .ok_or(LlmError::InvalidResponse);
            }
            Some(Ok(LlmDelta::ToolCallDelta(_))) => break Err(LlmError::InvalidResponse),
            Some(Err(error)) => break Err(error),
            None => break Err(LlmError::StreamTruncated),
        }
    };
    Completion {
        result,
        input,
        output,
    }
}
