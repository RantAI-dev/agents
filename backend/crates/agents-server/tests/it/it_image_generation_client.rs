//! Client-facing image-generation contract: proposal stream/history, durable job links, re-quote,
//! admin catalog read, job phase and owner-only output.
use crate::image_generation_support::*;

use std::sync::Arc;

use agents_worker::image_generation::process_next_job_for_tenant;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::Barrier;
use tower::ServiceExt;
use uuid::Uuid;

fn image_proposal_from_sse(body: &str, tool_name: &str) -> Option<Value> {
    for block in body.split("\n\n") {
        if !block.contains("event: tool_result") {
            continue;
        }
        let Some(data) = block.lines().find_map(|line| line.strip_prefix("data: ")) else {
            continue;
        };
        let value: Value = serde_json::from_str(data).ok()?;
        if value.get("name").and_then(Value::as_str) == Some(tool_name) {
            return value.get("imageProposal").cloned();
        }
    }
    None
}

async fn raw_bytes(
    fx: &Fixture,
    method: Method,
    path: &str,
    token: &str,
) -> TestResult<(StatusCode, HeaderMap, Vec<u8>)> {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())?;
    let response = fx.app.clone().oneshot(request).await?;
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await?.to_bytes().to_vec();
    Ok((status, headers, bytes))
}

async fn requote(
    fx: &Fixture,
    token: &str,
    proposal_id: Uuid,
    body: Value,
    key: Option<&str>,
) -> TestResult<(StatusCode, Value)> {
    fx.call_json(
        Method::POST,
        &format!("/v1/image-generation-proposals/{proposal_id}/quotes"),
        Some(token),
        Some(body),
        key,
    )
    .await
}

async fn live_quote_ids(fx: &Fixture, proposal_id: Uuid) -> TestResult<Vec<Uuid>> {
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM image_generation_quotes \
         WHERE tenant_id = $1 AND proposal_id = $2 \
           AND superseded_at IS NULL AND consumed_by_job_id IS NULL",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(ids)
}

#[tokio::test]
async fn image_proposal_reaches_stream_and_stored_chat_for_owner_only() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let args = json!({
        "purpose": "background",
        "prompt": "Abstract deep blue paper shapes. Leave the left half clear.",
        "aspectRatio": "16:9",
        "placement": "Landing page hero",
        "referenceHandles": [],
        "model": "tokenhub/seedream-image-v5.5",
        "settings": {"size": "2K", "background": "opaque", "seed": null},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "card-1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let body = fx
        .chat_turn(&fx.owner.token, chat, "Propose a background")
        .await?;
    let streamed = image_proposal_from_sse(&body, "generate_image")
        .ok_or_else(|| format!("missing imageProposal in stream: {body}"))?;
    let (proposal_id, quote_id) = create_proposal_via_db(&fx, chat).await?;
    assert_eq!(streamed.get("proposalId"), Some(&json!(proposal_id)));
    assert_eq!(streamed.get("quoteId"), Some(&json!(quote_id)));
    assert_eq!(streamed.get("status"), Some(&json!("proposed")));
    assert_eq!(streamed.get("maxCredits"), Some(&json!(30)));
    assert_eq!(
        streamed.get("model"),
        Some(&json!("tokenhub/seedream-image-v5.5"))
    );
    assert_eq!(streamed.get("aspectRatio"), Some(&json!("16:9")));
    assert_eq!(
        streamed.get("prompt"),
        Some(&json!(
            "Abstract deep blue paper shapes. Leave the left half clear."
        ))
    );
    assert_eq!(streamed.get("purpose"), Some(&json!("background")));
    assert_eq!(streamed.get("placement"), Some(&json!("Landing page hero")));
    assert!(
        streamed
            .get("quoteExpiresAt")
            .and_then(Value::as_str)
            .is_some_and(|value| value.ends_with('Z'))
    );
    assert_eq!(streamed.pointer("/settings/size"), Some(&json!("2K")));
    let mut keys: Vec<&str> = streamed
        .as_object()
        .map(|object| object.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "aspectRatio",
            "maxCredits",
            "model",
            "placement",
            "prompt",
            "proposalId",
            "purpose",
            "quoteExpiresAt",
            "quoteId",
            "settings",
            "status"
        ],
        "model-only text must stay out of imageProposal"
    );

    let (status, detail) = fx
        .call_json(
            Method::GET,
            &format!("/v1/chats/{chat}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let messages = detail
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let proposal_message = messages
        .iter()
        .find(|message| {
            message.get("id").and_then(Value::as_str) == Some(proposal_id.to_string().as_str())
        })
        .ok_or_else(|| format!("missing stored proposal tool message: {detail}"))?;
    assert_eq!(proposal_message.get("role"), Some(&json!("tool")));
    let stored = proposal_message
        .get("imageProposal")
        .ok_or("stored message missing imageProposal")?;
    assert_eq!(stored, &streamed);
    let serialized = stored.to_string();
    for forbidden in ["modelDisplayName", "referenceHandles", "\"message\""] {
        assert!(
            !serialized.contains(forbidden),
            "model-only text leaked: {serialized}"
        );
    }

    for token in [&fx.member.token, &fx.outsider.token] {
        let (status, denied) = fx
            .call_json(
                Method::GET,
                &format!("/v1/chats/{chat}"),
                Some(token),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    }
    Ok(())
}

#[tokio::test]
async fn durable_job_message_links_job_and_proposal_and_dto_exposes_proposal_id() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "link-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("proposalId"), Some(&json!(proposal_id)));
    assert_eq!(created.get("phase"), Some(&json!("queued")));
    assert_eq!(created.get("assetThumbnailUrl"), Some(&Value::Null));
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;

    let (status, detail) = fx
        .call_json(
            Method::GET,
            &format!("/v1/chats/{chat}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{detail}");
    let messages = detail
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let job_message = messages
        .iter()
        .find(|message| {
            message.get("id").and_then(Value::as_str) == Some(job_id.to_string().as_str())
        })
        .ok_or_else(|| format!("missing job tool message: {detail}"))?;
    assert_eq!(job_message.get("role"), Some(&json!("tool")));
    assert_eq!(
        job_message.get("imageGenerationJobId"),
        Some(&json!(job_id))
    );
    assert_eq!(
        job_message.get("imageProposalId"),
        Some(&json!(proposal_id))
    );
    let proposal_message = messages
        .iter()
        .find(|message| {
            message.get("id").and_then(Value::as_str) == Some(proposal_id.to_string().as_str())
        })
        .ok_or_else(|| format!("missing proposal tool message: {detail}"))?;
    assert_eq!(
        proposal_message.pointer("/imageProposal/status"),
        Some(&json!("approved"))
    );

    let (status, got) = fx
        .call_json(
            Method::GET,
            &format!("/v1/image-generations/{job_id}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got.get("proposalId"), Some(&json!(proposal_id)));

    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let job_proposal: Uuid = sqlx::query_scalar(
        "SELECT proposal_id FROM image_generation_jobs WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(job_proposal, proposal_id);
    Ok(())
}

#[tokio::test]
async fn requote_validates_persists_supersedes_and_owner_only_tenancy() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let (proposal_id, old_quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;

    let (status, missing) = requote(
        &fx,
        &fx.owner.token,
        proposal_id,
        json!({"prompt": "Edited"}),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    assert_eq!(error_code(&missing), "idempotency_key_required");

    for token in [&fx.member.token, &fx.outsider.token] {
        let (status, denied) = requote(
            &fx,
            token,
            proposal_id,
            json!({"prompt": "Edited"}),
            Some("denied-requote-key"),
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    }

    // Validation mirrors the tool: enabled models, capabilities, unknown keys and prompt length.
    let (status, bad_model) = requote(
        &fx,
        &fx.owner.token,
        proposal_id,
        json!({"model": "tokenhub/hy-image-v3.5"}),
        Some("bad-model-key"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_model}");
    assert_eq!(error_code(&bad_model), "invalid_request");
    assert_eq!(
        bad_model.pointer("/error/details/reason"),
        Some(&json!("model_unavailable"))
    );
    assert_eq!(
        bad_model.pointer("/error/errors/0/code"),
        Some(&json!("model_unavailable"))
    );

    let (status, unsupported) = requote(
        &fx,
        &fx.owner.token,
        proposal_id,
        json!({"settings": {"background": "transparent"}}),
        Some("unsupported-key"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{unsupported}");
    assert_eq!(
        unsupported.pointer("/error/errors/0/code"),
        Some(&json!("unsupported_setting"))
    );
    let unsupported_serialized = unsupported.to_string();
    assert!(unsupported_serialized.contains("opaque"), "{unsupported}");

    let (status, unknown) = requote(
        &fx,
        &fx.owner.token,
        proposal_id,
        json!({"settings": {"size": "2K", "providerUrl": "https://evil.test"}}),
        Some("unknown-key"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{unknown}");
    assert_eq!(
        unknown.pointer("/error/errors/0/code"),
        Some(&json!("unknown_setting"))
    );
    assert_eq!(
        unknown.pointer("/error/details/reason"),
        Some(&json!("unknown_setting"))
    );

    let (status, long_prompt) = requote(
        &fx,
        &fx.owner.token,
        proposal_id,
        json!({"prompt": "x".repeat(4001)}),
        Some("long-prompt-key"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{long_prompt}");
    assert_eq!(
        long_prompt.pointer("/error/errors/0/code"),
        Some(&json!("unsupported_setting"))
    );
    assert!(long_prompt.to_string().contains("4000"), "{long_prompt}");

    let (status, bad_ratio) = requote(
        &fx,
        &fx.owner.token,
        proposal_id,
        json!({"aspectRatio": "2:1"}),
        Some("bad-ratio-key"),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_ratio}");
    assert_eq!(
        bad_ratio.pointer("/error/errors/0/code"),
        Some(&json!("unsupported_setting"))
    );
    assert!(bad_ratio.to_string().contains("16:9"), "{bad_ratio}");

    // Owner control succeeds, updates the proposal revision and supersedes the old quote.
    let (status, requoted) = requote(
        &fx,
        &fx.owner.token,
        proposal_id,
        json!({
            "prompt": "Edited batik background",
            "aspectRatio": "4:3",
            "model": "tokenhub/seedream-image-v5.5",
            "settings": {"size": "1K"}
        }),
        Some("owner-requote-key"),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{requoted}");
    assert_eq!(
        requoted.get("prompt"),
        Some(&json!("Edited batik background"))
    );
    assert_eq!(requoted.get("aspectRatio"), Some(&json!("4:3")));
    assert_eq!(
        requoted.get("model"),
        Some(&json!("tokenhub/seedream-image-v5.5"))
    );
    assert_eq!(requoted.get("maxCredits"), Some(&json!(20)));
    assert_eq!(requoted.pointer("/settings/size"), Some(&json!("1K")));
    assert!(
        requoted
            .get("expiresAt")
            .and_then(Value::as_str)
            .is_some_and(|value| value.ends_with('Z'))
    );
    let new_quote_id: Uuid =
        serde_json::from_value(requoted.get("quoteId").cloned().ok_or("quote id")?)?;
    assert_ne!(new_quote_id, old_quote_id);
    let live = live_quote_ids(&fx, proposal_id).await?;
    assert_eq!(live, vec![new_quote_id], "only the new quote is live");

    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let (prompt, aspect, model, settings): (String, String, String, Value) = sqlx::query_as(
        "SELECT prompt, aspect_ratio, model_key, settings_json \
         FROM image_generation_proposals WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .fetch_one(tx.conn())
    .await?;
    let old_superseded: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT superseded_at FROM image_generation_quotes WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(old_quote_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(prompt, "Edited batik background");
    assert_eq!(aspect, "4:3");
    assert_eq!(model, "tokenhub/seedream-image-v5.5");
    assert_eq!(settings.get("size"), Some(&json!("1K")));
    assert!(old_superseded.is_some(), "old quote must be superseded");

    // Superseded quote and changed approval body are refused without a job.
    let (status, stale) = approve(
        &fx,
        chat,
        proposal_id,
        old_quote_id,
        "stale-quote-key",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(
        stale.pointer("/error/details/reason"),
        Some(&json!("quote_superseded"))
    );
    let (status, changed_model) = approve(
        &fx,
        chat,
        proposal_id,
        new_quote_id,
        "changed-model-key",
        json!({"model": "tokenhub/hy-image-v3.5"}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{changed_model}");
    assert_eq!(
        changed_model.pointer("/error/details/reason"),
        Some(&json!("quote_superseded"))
    );
    let (status, changed_settings) = approve(
        &fx,
        chat,
        proposal_id,
        new_quote_id,
        "changed-settings-key",
        json!({"settings": {"size": "2K"}}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{changed_settings}");
    assert_eq!(
        changed_settings.pointer("/error/details/reason"),
        Some(&json!("quote_superseded"))
    );
    assert_eq!(fx.job_count(fx.tenant).await?, 0);

    // Live quote dispatches exactly what was re-quoted.
    let (status, created) =
        approve(&fx, chat, proposal_id, new_quote_id, "fresh-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("reservedCredits"), Some(&json!(20)));
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let (prompt, aspect, model, settings): (String, String, String, Value) = sqlx::query_as(
        "SELECT prompt, aspect_ratio, model_key, settings_json \
         FROM image_generation_jobs WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(prompt, "Edited batik background");
    assert_eq!(aspect, "4:3");
    assert_eq!(model, "tokenhub/seedream-image-v5.5");
    assert_eq!(settings.get("size"), Some(&json!("1K")));
    Ok(())
}

#[tokio::test]
async fn concurrent_requotes_leave_one_live_quote_and_old_quote_conflicts() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let (proposal_id, _quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let barrier = Arc::new(Barrier::new(2));
    let mut futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for (index, prompt) in ["Variant A", "Variant B"].into_iter().enumerate() {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let key = format!("concurrent-requote-{index}");
        futures.push(Box::pin(async move {
            barrier.wait().await;
            requote(
                fx_ref,
                &fx_ref.owner.token,
                proposal_id,
                json!({"prompt": prompt, "settings": {"size": "1K"}}),
                Some(&key),
            )
            .await
        }));
    }
    let results = join_all(futures).await;
    let mut by_quote = std::collections::HashMap::new();
    for result in results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let quote_id: Uuid =
            serde_json::from_value(value.get("quoteId").cloned().ok_or("quote id")?)?;
        by_quote.insert(quote_id, value);
    }
    assert_eq!(by_quote.len(), 2, "both calls returned distinct quote ids");
    let live = live_quote_ids(&fx, proposal_id).await?;
    assert_eq!(live.len(), 1, "exactly one live quote remains: {live:?}");
    let live_quote = live.first().copied().ok_or("live quote")?;
    assert!(by_quote.contains_key(&live_quote));
    let superseded = by_quote
        .keys()
        .copied()
        .find(|quote| *quote != live_quote)
        .ok_or("superseded quote")?;

    let (status, stale) = approve(
        &fx,
        chat,
        proposal_id,
        superseded,
        "concurrent-superseded-key",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(
        stale.pointer("/error/details/reason"),
        Some(&json!("quote_superseded"))
    );
    assert_eq!(fx.job_count(fx.tenant).await?, 0);

    let (status, created) = approve(
        &fx,
        chat,
        proposal_id,
        live_quote,
        "concurrent-live-key",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let live_response = by_quote.get(&live_quote).ok_or("live response")?;
    let expected_prompt = live_response
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or("live prompt")?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let job_prompt: String = sqlx::query_scalar(
        "SELECT prompt FROM image_generation_jobs WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(job_prompt, expected_prompt);
    assert_eq!(fx.job_count(fx.tenant).await?, 1);
    Ok(())
}

#[tokio::test]
async fn admin_catalog_read_requires_admin_and_isolates_workspace_settings() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false).await?;
    let (status, order) = fx
        .put_image_settings(
            &fx.owner.token,
            json!({"fallbackOrder": [
                "tokenhub/seedream-image-v5.5",
                "tokenhub/hy-image-v3.5"
            ]}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{order}");
    let (status, disabled) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub/hy-image-v3.5",
            Some(&fx.owner.token),
            Some(json!({"isEnabled": false})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{disabled}");
    let (status, caps) = fx
        .put_image_settings(
            &fx.owner.token,
            json!({
                "perJobCreditCap": 123,
                "monthlyCreditCap": 456,
                "defaultSettings": {"size": "1K", "background": "opaque"}
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{caps}");
    assert_eq!(caps.get("perJobCreditCap"), Some(&json!(123)));
    assert_eq!(caps.get("monthlyCreditCap"), Some(&json!(456)));

    let (status, denied) = fx
        .call_json(
            Method::GET,
            "/v1/admin/image-models",
            Some(&fx.member.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(error_code(&denied), "permission_denied");

    let (status, owner_list) = fx
        .call_json(
            Method::GET,
            "/v1/admin/image-models",
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{owner_list}");
    let data = owner_list
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(data.len(), 7, "all catalog entries including disabled ones");
    let seedream = data
        .iter()
        .find(|entry| {
            entry.get("key").and_then(Value::as_str) == Some("tokenhub/seedream-image-v5.5")
        })
        .ok_or("seedream entry")?;
    assert_eq!(
        seedream.get("displayName"),
        Some(&json!("Seedream Image 5.5"))
    );
    assert!(
        seedream
            .get("strengthNote")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
    );
    assert_eq!(
        seedream.pointer("/capabilities/aspectRatios/3"),
        Some(&json!("16:9"))
    );
    assert!(matches!(
        seedream.get("costTier").and_then(Value::as_str),
        Some("low" | "medium" | "high")
    ));
    assert_eq!(seedream.get("isEnabled"), Some(&json!(true)));
    assert_eq!(seedream.get("enabled"), Some(&json!(true)));
    assert_eq!(seedream.get("isDefault"), Some(&json!(true)));
    assert_eq!(seedream.get("fallbackOrder"), Some(&json!(1)));
    let hy = data
        .iter()
        .find(|entry| entry.get("key").and_then(Value::as_str) == Some("tokenhub/hy-image-v3.5"))
        .ok_or("hy entry")?;
    assert_eq!(hy.get("isEnabled"), Some(&json!(true)));
    assert_eq!(hy.get("enabled"), Some(&json!(false)));
    assert_eq!(hy.get("isDefault"), Some(&json!(false)));
    assert_eq!(hy.get("fallbackOrder"), Some(&json!(2)));
    assert_eq!(owner_list.get("perJobCreditCap"), Some(&json!(123)));
    assert_eq!(owner_list.get("monthlyCreditCap"), Some(&json!(456)));
    assert_eq!(
        owner_list.pointer("/defaultSettings/size"),
        Some(&json!("1K"))
    );
    let serialized = owner_list.to_string();
    for forbidden in ["perImage", "perOutput", "micro"] {
        assert!(!serialized.contains(forbidden), "leaked {forbidden}");
    }

    let (status, other_list) = fx
        .call_json(
            Method::GET,
            "/v1/admin/image-models",
            Some(&fx.outsider.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{other_list}");
    let other_data = other_list
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(other_data.len(), 7);
    assert!(other_data.iter().all(|entry| {
        entry.get("enabled") == Some(&json!(false))
            && entry.get("isDefault") == Some(&json!(false))
            && entry.get("fallbackOrder") == Some(&Value::Null)
    }));
    assert_eq!(other_list.get("perJobCreditCap"), Some(&Value::Null));
    assert_eq!(other_list.get("monthlyCreditCap"), Some(&Value::Null));
    assert_eq!(
        other_list.get("defaultSettings"),
        Some(&json!({})),
        "tenant B sees no tenant A settings"
    );
    Ok(())
}

#[tokio::test]
async fn job_phase_and_output_route_serve_owner_only_bytes() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "phase-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;

    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    sqlx::query(
        "UPDATE image_generation_jobs SET status = 'running', provider_state = 'pending' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let (status, generating) = fx
        .call_json(
            Method::GET,
            &format!("/v1/image-generations/{job_id}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{generating}");
    assert_eq!(generating.get("phase"), Some(&json!("generating")));

    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    sqlx::query(
        "UPDATE image_generation_jobs SET provider_state = 'completed' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let (status, finalizing) = fx
        .call_json(
            Method::GET,
            &format!("/v1/image-generations/{job_id}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{finalizing}");
    assert_eq!(finalizing.get("phase"), Some(&json!("finalizing")));

    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    sqlx::query(
        "UPDATE image_generation_jobs SET status = 'queued', provider_state = 'pending' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let transport = Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!(
                "../../../agents-runtime/tests/golden/image-generation-tokenhub-seedream-response.json"
            )
            .to_owned(),
        ),
        StubReply::Image(tiny_png(), "image/png".to_owned()),
    ]));
    let image_provider = provider(Arc::clone(&transport));
    let staged =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, image_provider.as_ref())
            .await?
            .ok_or("staged outcome")?;
    assert_eq!(
        staged,
        agents_worker::image_generation::ImageJobRunOutcome::Finalizing
    );
    let outcome = crate::image_generation_support::settle_generation(&fx, image_provider.as_ref())
        .await?
        .ok_or("job outcome")?;
    assert!(
        matches!(
            outcome,
            agents_worker::image_generation::ImageJobRunOutcome::Succeeded { .. }
        ),
        "{outcome:?}"
    );

    let (status, done) = fx
        .call_json(
            Method::GET,
            &format!("/v1/image-generations/{job_id}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done.get("phase"), Some(&json!("done")));
    let asset_id: Uuid = serde_json::from_value(done.get("assetId").cloned().ok_or("asset id")?)?;
    assert_eq!(
        done.get("assetThumbnailUrl"),
        Some(&json!(format!("/v1/assets/{asset_id}/thumbnail")))
    );

    let (status, headers, bytes) = raw_bytes(
        &fx,
        Method::GET,
        &format!("/v1/image-generations/{job_id}/output"),
        &fx.owner.token,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("image/png")
    );
    assert!(bytes.starts_with(b"\x89PNG"), "canonical rendition is PNG");
    assert!(!asset_id.is_nil());

    let (status, headers, thumb) = raw_bytes(
        &fx,
        Method::GET,
        &format!("/v1/assets/{asset_id}/thumbnail"),
        &fx.owner.token,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("image/png")
    );
    assert!(thumb.starts_with(b"\x89PNG"), "thumbnail is PNG");

    for token in [&fx.member.token, &fx.outsider.token] {
        let (status, _headers, bytes) = raw_bytes(
            &fx,
            Method::GET,
            &format!("/v1/image-generations/{job_id}/output"),
            token,
        )
        .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "denied output leaked bytes");
        assert!(
            !bytes.starts_with(b"\x89PNG"),
            "denied output leaked image bytes"
        );
        let (status, _headers, bytes) = raw_bytes(
            &fx,
            Method::GET,
            &format!("/v1/assets/{asset_id}/thumbnail"),
            token,
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "denied thumbnail leaked bytes"
        );
        assert!(
            !bytes.starts_with(b"\x89PNG"),
            "denied thumbnail leaked image bytes"
        );
    }
    Ok(())
}
