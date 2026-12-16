//! Model request streaming and side-call usage accounting for Motion edit proposals.

use agents_db::DbPool;
use agents_kernel::{TenantId, UserId};
use agents_llm::TokenUsage;
use agents_llm::client::{Cancel, LlmClient, LlmDelta, LlmRequest};
use agents_llm::provider::{detect_provider_family, is_loopback_base_url};
use serde_json::Value;

use super::proposal_generate::ProposalLlmConfig;
use crate::usage::{SideUsage, UsagePurpose, record_side_usage};

const GENERATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
const MAX_MODEL_REPLY_BYTES: usize = 1_048_576;

pub(super) struct ModelSession {
    client: LlmClient,
    provider_family: &'static str,
    model: String,
    base_url: String,
    api_key: String,
}

impl ModelSession {
    pub(super) fn new(llm: &ProposalLlmConfig, base_url: &str, model: &str) -> Self {
        let mut builder = LlmClient::builder().deadlines(llm.deadlines);
        if is_loopback_base_url(base_url) {
            builder = builder.allow_loopback_for_tests();
        }
        Self {
            client: builder.build(),
            provider_family: detect_provider_family(base_url),
            model: model.to_owned(),
            base_url: base_url.to_owned(),
            api_key: llm.api_key.as_deref().unwrap_or("").to_owned(),
        }
    }

    /// Streams one complete reply and records its usage. Returns `None` when interrupted or
    /// oversized, matching the existing unavailable failure without starting another call.
    pub(super) async fn reply(
        &self,
        pool: &DbPool,
        tenant: TenantId,
        user: UserId,
        messages: Vec<Value>,
    ) -> Option<String> {
        let mut request = LlmRequest::new(
            self.provider_family,
            &self.model,
            &self.base_url,
            &self.api_key,
        );
        request.messages = messages;
        let mut stream = self.client.stream(request, Cancel::never());
        let mut text = String::new();
        let mut usage: Option<TokenUsage> = None;
        let whole = tokio::time::timeout(GENERATION_TIMEOUT, async {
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
            record_usage(pool, tenant, user, self.provider_family, &self.model, usage).await;
        }
        whole.then_some(text)
    }
}

async fn record_usage(
    pool: &DbPool,
    tenant: TenantId,
    user: UserId,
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
        purpose: UsagePurpose::PrismMotionProposal,
        cost_micro_usd: 0,
    };
    if record_side_usage(&mut tx, side, usage).await.is_err() || tx.commit().await.is_err() {
        tracing::warn!("motion proposal usage not recorded");
    }
}
