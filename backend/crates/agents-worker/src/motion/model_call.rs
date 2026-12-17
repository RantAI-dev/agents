//! Shared bounded JSON model call for Motion side work: tenant PII masking, placeholder restore,
//! usage accounting and the 4-part deadlines client. Proposals and storyboard builds reuse this
//! instead of keeping two copies of the plumbing.

use std::sync::Arc;
use std::time::Duration;

use agents_db::DbPool;
use agents_db::ai_policy::AiPolicyStore;
use agents_guard::{CompiledPolicy, Placeholders, pseudonymize_with};
use agents_kernel::{TenantId, UserId};
use agents_llm::TokenUsage;
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmRequest};
use agents_llm::deadlines::StreamDeadlines;
use agents_llm::provider::{detect_provider_family, is_loopback_base_url};
use serde_json::{Value, json};

use crate::usage::{SideUsage, UsagePurpose, record_side_usage};

const MODEL_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_MODEL_REPLY_BYTES: usize = 1_048_576;

/// Model endpoint settings passed by the API server or assembled from the worker environment.
#[derive(Debug, Clone, Default)]
pub struct ProposalLlmConfig {
    pub base_url: Option<Arc<str>>,
    pub api_key: Option<Arc<str>>,
    pub deadlines: StreamDeadlines,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelCallError {
    pub code: &'static str,
    pub diagnostic: &'static str,
}

/// One turn of a model conversation. Non-system turns are pseudonymized with the tenant policy
/// before they leave the process.
#[derive(Debug, Clone)]
pub(crate) struct CallTurn {
    role: CallRole,
    content: String,
}

#[derive(Debug, Clone, Copy)]
enum CallRole {
    System,
    User,
    Assistant,
}

impl CallTurn {
    pub(crate) fn system(content: &str) -> Self {
        Self {
            role: CallRole::System,
            content: content.to_owned(),
        }
    }

    pub(crate) fn user(content: impl Into<String>) -> Self {
        Self {
            role: CallRole::User,
            content: content.into(),
        }
    }

    pub(crate) fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: CallRole::Assistant,
            content: content.into(),
        }
    }

    fn role_name(&self) -> &'static str {
        match self.role {
            CallRole::System => "system",
            CallRole::User => "user",
            CallRole::Assistant => "assistant",
        }
    }
}

/// Result of a completed model reply. `text` carries the restored reply for callers that may send
/// it back as an assistant repair turn.
pub(crate) enum JsonCallReply {
    Parsed { value: Value, text: String },
    Invalid { error: ModelCallError, text: String },
}

fn extract_json_object(reply: &str) -> Option<String> {
    let unwrapped = agents_sandbox::artifact_tags::unwrap_fence(reply.trim());
    let trimmed = unwrapped.trim();
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end < start {
        return None;
    }
    trimmed.get(start..=end).map(ToOwned::to_owned)
}

fn restore_value(value: &mut Value, placeholders: &Placeholders) {
    match value {
        Value::String(text) => {
            *text = placeholders.restore(text);
        }
        Value::Array(items) => {
            for item in items {
                restore_value(item, placeholders);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                restore_value(item, placeholders);
            }
        }
        _ => {}
    }
}

async fn record_usage(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
    purpose: UsagePurpose,
    provider_family: &str,
    model: &str,
    usage: TokenUsage,
) {
    let Ok(mut tx) = pool.begin_tenant(tenant, Some(user)).await else {
        return;
    };
    let side = SideUsage {
        agent_id: None,
        is_incognito: false,
        provider_family,
        catalog_model: model,
        purpose,
        cost_micro_usd: 0,
    };
    if record_side_usage(&mut tx, side, usage).await.is_err() || tx.commit().await.is_err() {
        tracing::warn!("motion model side usage not recorded");
    }
}

async fn load_policy(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
) -> Result<CompiledPolicy, ModelCallError> {
    let mut tx = pool
        .begin_tenant(tenant, Some(user))
        .await
        .map_err(|_| ModelCallError {
            code: "internal",
            diagnostic: "The model request could not be prepared.",
        })?;
    let ai_policy = AiPolicyStore::get(&mut tx).await.ok();
    let _ = tx.commit().await;
    let Some(ai_policy) = ai_policy else {
        return Err(ModelCallError {
            code: "internal",
            diagnostic: "The workspace privacy policy could not be loaded.",
        });
    };
    CompiledPolicy::compile(&ai_policy.policy.pii).map_err(|_| ModelCallError {
        code: "internal",
        diagnostic: "The workspace privacy policy could not be loaded.",
    })
}

/// Calls the workspace model with one system prompt and one raw user prompt. The user prompt is
/// pseudonymized before it leaves the process; JSON strings in the reply restore those
/// placeholders before the caller validates the typed object. Usage is recorded under `purpose`.
///
/// # Errors
/// Returns a caller-safe failure when the policy, model configuration, stream or reply JSON fails.
#[allow(
    clippy::too_many_arguments,
    reason = "shared call needs the tenant, masked prompt, system prompt, purpose and model identity"
)]
pub(crate) async fn call_json_model(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    purpose: UsagePurpose,
    system_prompt: &str,
    raw_user_prompt: &str,
    model: &str,
) -> Result<Value, ModelCallError> {
    let turns = [
        CallTurn::system(system_prompt),
        CallTurn::user(raw_user_prompt),
    ];
    match call_json_conversation(pool, llm, tenant, user, purpose, &turns, model).await? {
        JsonCallReply::Parsed { value, .. } => Ok(value),
        JsonCallReply::Invalid { error, .. } => Err(error),
    }
}

/// Calls the workspace model with a full conversation. Every non-system turn is pseudonymized
/// with one placeholder table per call, the reply is restored before validation, and usage is
/// recorded under `purpose` even when the reply is interrupted or unparseable.
///
/// # Errors
/// Returns a caller-safe failure when the policy, model configuration or stream fails.
#[allow(
    clippy::too_many_arguments,
    reason = "shared conversation call needs tenant identity, purpose, turns and model settings"
)]
pub(crate) async fn call_json_conversation(
    pool: &DbPool,
    llm: &ProposalLlmConfig,
    tenant: TenantId,
    user: UserId,
    purpose: UsagePurpose,
    turns: &[CallTurn],
    model: &str,
) -> Result<JsonCallReply, ModelCallError> {
    let policy = load_policy(pool, tenant, user).await?;
    let Some(base_url) = llm.base_url.as_deref() else {
        return Err(ModelCallError {
            code: "unavailable",
            diagnostic: "No model is configured for this workspace.",
        });
    };
    let provider_family = detect_provider_family(base_url);
    let mut builder = LlmClient::builder().deadlines(llm.deadlines);
    if is_loopback_base_url(base_url) {
        builder = builder.allow_loopback_for_tests();
    }
    let client = builder.build();
    let mut request = LlmRequest::new(
        provider_family,
        model,
        base_url,
        llm.api_key.as_deref().unwrap_or(""),
    );
    let mut placeholders = Placeholders::default();
    for turn in turns {
        let content = match turn.role {
            CallRole::System => turn.content.clone(),
            CallRole::User | CallRole::Assistant => {
                pseudonymize_with(&policy, &mut placeholders, &turn.content)
            }
        };
        request.messages.push(json!({
            "role": turn.role_name(),
            "content": content,
        }));
    }
    let mut stream = client.stream(request, Cancel::never());
    let mut text = String::new();
    let mut usage: Option<TokenUsage> = None;
    let whole = tokio::time::timeout(MODEL_TIMEOUT, async {
        while let Some(delta) = stream.next_delta().await {
            match delta {
                Ok(LlmDelta::Text(part)) => {
                    if text.len().saturating_add(part.len()) > MAX_MODEL_REPLY_BYTES {
                        return false;
                    }
                    text.push_str(&part);
                }
                Ok(LlmDelta::Usage(reported)) => usage = Some(reported),
                Ok(LlmDelta::Done) => return true,
                Ok(LlmDelta::ToolCallDelta(_)) => {}
                Err(_) => return false,
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    drop(stream);
    if let Some(usage) = usage {
        record_usage(pool, tenant, user, purpose, provider_family, model, usage).await;
    }
    if !whole {
        return Err(ModelCallError {
            code: "unavailable",
            diagnostic: "The model reply was interrupted.",
        });
    }
    let restored_text = placeholders.restore(&text);
    let Some(raw_json) = extract_json_object(&text) else {
        return Ok(JsonCallReply::Invalid {
            error: ModelCallError {
                code: "motion_invalid",
                diagnostic: "The model did not return a JSON object.",
            },
            text: restored_text,
        });
    };
    match serde_json::from_str::<Value>(&raw_json) {
        Ok(mut reply_value) => {
            restore_value(&mut reply_value, &placeholders);
            Ok(JsonCallReply::Parsed {
                value: reply_value,
                text: restored_text,
            })
        }
        Err(_) => Ok(JsonCallReply::Invalid {
            error: ModelCallError {
                code: "motion_invalid",
                diagnostic: "The model did not return valid JSON.",
            },
            text: restored_text,
        }),
    }
}
