//! P1 image-generation acceptance: catalog/preferences, proposal-only tools, approval races,
//! settlement, tenancy and mutation guards.
use crate::image_generation_support::*;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Barrier;
use uuid::Uuid;

#[tokio::test]
async fn image_catalog_admin_preferences_and_capability_visibility() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    // Unauth list denied; authenticated member receives no enabled models by default.
    let (status, _) = fx
        .call_json(Method::GET, "/v1/image-models", None, None, None)
        .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = fx
        .call_json(
            Method::GET,
            "/v1/image-models",
            Some(&fx.member.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body.get("data").and_then(Value::as_array).map(Vec::len),
        Some(0)
    );
    assert!(body.get("nextCursor").is_some());

    // Admin deny for non-admin member; paired owner-admin control succeeds.
    let (status, denied) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub/seedream-image-v5.5",
            Some(&fx.member.token),
            Some(json!({"isEnabled": true})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(error_code(&denied), "permission_denied");
    fx.enable_model("tokenhub/seedream-image-v5.5", true, 1)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false, 2).await?;
    let (status, admin) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub/seedream-image-v5.5",
            Some(&fx.owner.token),
            Some(json!({"perJobCreditCap": 200, "monthlyCreditCap": 2000})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{admin}");
    assert_eq!(admin.get("isDefault"), Some(&json!(true)));
    assert_eq!(admin.get("perJobCreditCap"), Some(&json!(200)));
    let (status, encoded) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub%2Fseedream-image-v5.5",
            Some(&fx.owner.token),
            Some(json!({"fallbackOrder": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{encoded}");
    let (status, unknown) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/not/a-model",
            Some(&fx.owner.token),
            Some(json!({"isEnabled": true})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{unknown}");

    // Listing shows enabled models with capabilities and relative cost tiers only.
    let (status, list) = fx
        .call_json(
            Method::GET,
            "/v1/image-models",
            Some(&fx.member.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{list}");
    let data = list
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(data.len(), 2, "{list}");
    let first = data.first().cloned().unwrap_or(Value::Null);
    assert_eq!(
        first.get("key").and_then(Value::as_str),
        Some("tokenhub/seedream-image-v5.5")
    );
    assert_eq!(first.get("isDefault"), Some(&json!(true)));
    assert!(
        matches!(
            first.get("costTier").and_then(Value::as_str),
            Some("low" | "medium" | "high")
        ),
        "{first}"
    );
    let serialized = list.to_string();
    for forbidden in [
        "perImage",
        "perOutput",
        "micro",
        "maxCredits",
        "apiKey",
        "TENCENT_KEY",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "leaked {forbidden}: {serialized}"
        );
    }
    // Cross-tenant isolation: Tenant B has no enabled models.
    let (status, other) = fx
        .call_json(
            Method::GET,
            "/v1/image-models",
            Some(&fx.outsider.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(
        other.get("data").and_then(Value::as_array).map(Vec::len),
        Some(0)
    );

    // Per-user default: valid enabled model succeeds; disabled/unknown or other-tenant model fails.
    let (status, prefs) = fx
        .call_json(
            Method::PUT,
            "/v1/me/preferences",
            Some(&fx.member.token),
            Some(json!({"defaultImageModel": "tokenhub/seedream-image-v5.5"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{prefs}");
    assert_eq!(
        prefs.get("defaultImageModel").and_then(Value::as_str),
        Some("tokenhub/seedream-image-v5.5")
    );
    let (status, got_prefs) = fx
        .call_json(
            Method::GET,
            "/v1/me/preferences",
            Some(&fx.member.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{got_prefs}");
    assert_eq!(
        got_prefs.get("defaultImageModel").and_then(Value::as_str),
        Some("tokenhub/seedream-image-v5.5")
    );
    let (status, bad) = fx
        .call_json(
            Method::PUT,
            "/v1/me/preferences",
            Some(&fx.member.token),
            Some(json!({"defaultImageModel": "tokenhub/kling-image-v4"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    assert_eq!(error_code(&bad), "invalid_request");
    let (status, other_pref) = fx
        .call_json(
            Method::PUT,
            "/v1/me/preferences",
            Some(&fx.outsider.token),
            Some(json!({"defaultImageModel": "tokenhub/seedream-image-v5.5"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{other_pref}");
    let (status, cleared) = fx
        .call_json(
            Method::PUT,
            "/v1/me/preferences",
            Some(&fx.member.token),
            Some(json!({"defaultImageModel": null})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared.get("defaultImageModel"), Some(&Value::Null));

    // Rate rows are append-only like model_pricing_rates.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant, None).await?;
        let mutated = sqlx::query(
            "UPDATE image_model_rates SET note = 'tampered'              WHERE id = '01900000-0000-7000-8000-000000009401'",
        )
        .execute(tx.conn())
        .await;
        assert!(mutated.is_err(), "rate rows must reject UPDATE");
        let _ = tx.rollback().await;
    }
    Ok(())
}

#[tokio::test]
async fn image_tools_list_validate_and_propose_without_dispatch() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true, 1)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false, 2).await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let before_credits = fx.available_credits(fx.tenant).await?;

    // list_image_models returns enabled models, capabilities and a cost tier only.
    fx.llm
        .enqueue_chat(sse_tool_calls(&[("list-1", "list_image_models", "{}")]))?;
    fx.llm.enqueue_chat(sse_text("Models listed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "What image models exist?")
        .await?;
    let requests = fx.llm.chat_requests();
    assert!(requests.len() >= 2, "expected tool loop and synthesis");
    let first: Value = serde_json::from_str(requests.first().map(String::as_str).unwrap_or("{}"))?;
    let tool_names: Vec<&str> = first
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| tool.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(tool_names.contains(&"list_image_models"), "{tool_names:?}");
    assert!(tool_names.contains(&"generate_image"), "{tool_names:?}");
    let second: Value = serde_json::from_str(requests.get(1).map(String::as_str).unwrap_or("{}"))?;
    let tool_content = second
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages
                .iter()
                .rev()
                .find(|message| message.get("role").and_then(Value::as_str) == Some("tool"))
        })
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(
        tool_content.contains("tokenhub/seedream-image-v5.5"),
        "{tool_content}"
    );
    assert!(tool_content.contains("costTier"), "{tool_content}");
    assert!(tool_content.contains("capabilities"), "{tool_content}");
    assert!(!tool_content.contains("perImage"), "{tool_content}");
    assert!(!tool_content.contains("micro"), "{tool_content}");

    // Valid proposal: persisted proposal + quote, no credit hold, no job, no provider call.
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K", "background": "opaque", "seed": null}),
    )
    .await?;
    assert!(!proposal_id.is_nil() && !quote_id.is_nil());
    assert_eq!(fx.available_credits(fx.tenant).await?, before_credits);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let proposal_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM image_generation_proposals WHERE tenant_id = $1")
            .bind(fx.tenant.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    let quote_max: i64 = sqlx::query_scalar(
        "SELECT quoted_max_credits FROM image_generation_quotes WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(quote_id)
    .fetch_one(tx.conn())
    .await?;
    let reservations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM credit_reservations WHERE tenant_id = $1")
            .bind(fx.tenant.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(proposal_count, 1);
    assert_eq!(quote_max, 30);
    assert_eq!(reservations, 0);
    assert!(
        fx.llm
            .chat_requests()
            .last()
            .is_some_and(|body| body.contains(&proposal_id.to_string()))
    );

    // Unsupported settings come back with allowed values and create no proposal.
    let args = json!({
        "purpose": "logo_plate",
        "prompt": "Batik pattern",
        "aspectRatio": "21:9",
        "model": "tokenhub/hy-image-v3.5",
        "settings": {"background": "transparent", "seed": 7},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "bad-1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm
        .enqueue_chat(sse_text("Could not use those settings."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Try transparent 21:9")
        .await?;
    let last = fx.llm.chat_requests().last().cloned().unwrap_or_default();
    assert!(last.contains("unsupported_setting"), "{last}");
    assert!(last.contains("opaque"), "{last}");
    assert!(last.contains("16:9"), "{last}");

    // Unknown setting keys are refused, never passed through.
    let unknown_args = json!({
        "purpose": "background",
        "prompt": "Shapes",
        "aspectRatio": "16:9",
        "settings": {"size": "2K", "providerUrl": "https://evil.test"},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "bad-2",
        "generate_image",
        &unknown_args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Unknown setting refused."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Try unknown setting")
        .await?;
    let last = fx.llm.chat_requests().last().cloned().unwrap_or_default();
    assert!(last.contains("unknown_setting"), "{last}");

    // Uncatalogued key and a provider URL are refused before any quote.
    for (index, model) in ["tokenhub/kling-image-v4", "https://evil.test/image"]
        .iter()
        .enumerate()
    {
        let args = json!({
            "purpose": "background",
            "prompt": "Shapes",
            "aspectRatio": "16:9",
            "model": model,
        });
        fx.llm.enqueue_chat(sse_tool_calls(&[(
            &format!("bad-model-{index}"),
            "generate_image",
            &args.to_string(),
        )]))?;
        fx.llm.enqueue_chat(sse_text("Model refused."))?;
        let _ = fx
            .chat_turn(&fx.owner.token, chat, "Try unavailable model")
            .await?;
        let last = fx.llm.chat_requests().last().cloned().unwrap_or_default();
        assert!(last.contains("model_unavailable"), "{last}");
    }
    // After an admin disables a model it disappears from the tool list immediately.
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
    fx.llm
        .enqueue_chat(sse_tool_calls(&[("list-2", "list_image_models", "{}")]))?;
    fx.llm.enqueue_chat(sse_text("Listed again."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "List models again")
        .await?;
    let last = fx.llm.chat_requests().last().cloned().unwrap_or_default();
    assert!(last.contains("tokenhub/seedream-image-v5.5"), "{last}");
    assert!(!last.contains("tokenhub/hy-image-v3.5"), "{last}");
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let proposals: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM image_generation_proposals WHERE tenant_id = $1")
            .bind(fx.tenant.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    let jobs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM image_generation_jobs")
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;
    assert_eq!(proposals, 1, "invalid calls must not create proposals");
    assert_eq!(jobs, 0, "the tool never dispatches");
    Ok(())
}

#[tokio::test]
async fn image_approval_requires_idempotency_and_tenancy_pairs_owner_controls() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true, 1)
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

    // Approval missing Idempotency-Key is rejected.
    let (status, missing) = fx
        .call_json(
            Method::POST,
            &format!("/v1/chats/{chat}/image-generations"),
            Some(&fx.owner.token),
            Some(json!({
                "proposalId": proposal_id,
                "quoteId": quote_id,
                "applyOnSuccess": false
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    assert_eq!(error_code(&missing), "idempotency_key_required");

    // Non-owner member and cross-tenant outsider get 404; owner succeeds on the same resource.
    for token in [&fx.member.token, &fx.outsider.token] {
        let (status, denied) = fx
            .call_json(
                Method::POST,
                &format!("/v1/chats/{chat}/image-generations"),
                Some(token),
                Some(json!({
                    "proposalId": proposal_id,
                    "quoteId": quote_id,
                    "applyOnSuccess": false
                })),
                Some("denied-key"),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    }
    let (status, created) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        "owner-approval",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    assert_eq!(created.get("status"), Some(&json!("queued")));
    assert_eq!(created.get("reservedCredits"), Some(&json!(30)));
    assert_eq!(created.get("chargedCredits"), Some(&Value::Null));
    assert_eq!(created.get("assetId"), Some(&Value::Null));

    // GET job: member/outsider denied, owner control succeeds. Cross-tenant SQL read returns none.
    for token in [&fx.member.token, &fx.outsider.token] {
        let (status, denied) = fx
            .call_json(
                Method::GET,
                &format!("/v1/image-generations/{job_id}"),
                Some(token),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    }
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
    assert_eq!(got.get("status"), Some(&json!("queued")));
    let (status, chat_view) = fx
        .call_json(
            Method::GET,
            &format!("/v1/chats/{chat}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{chat_view}");
    let queued_messages = chat_view
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        queued_messages.iter().any(|message| {
            message.get("id").and_then(Value::as_str) == Some(job_id.to_string().as_str())
                && message.get("role").and_then(Value::as_str) == Some("tool")
                && message.get("content").and_then(Value::as_str)
                    == Some("Image generation queued.")
        }),
        "approval records the chat tool entry atomically: {chat_view}"
    );
    let mut other_tx = fx.pool.begin_tenant(fx.other_tenant, None).await?;
    let foreign: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM image_generation_jobs WHERE id = $1")
            .bind(job_id)
            .fetch_optional(other_tx.conn())
            .await?;
    other_tx.commit().await?;
    assert_eq!(foreign, None, "RLS hides foreign tenant jobs");

    // Cancel: member/outsider denied, owner control succeeds and repeat cancel returns cancelled.
    for token in [&fx.member.token, &fx.outsider.token] {
        let (status, denied) = fx
            .call_json(
                Method::POST,
                &format!("/v1/image-generations/{job_id}/cancel"),
                Some(token),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");
    }
    let (status, cancelled) = fx
        .call_json(
            Method::POST,
            &format!("/v1/image-generations/{job_id}/cancel"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    assert_eq!(cancelled.get("status"), Some(&json!("cancelled")));
    assert_eq!(cancelled.get("chargedCredits"), Some(&json!(0)));
    let (_, repeat) = fx
        .call_json(
            Method::POST,
            &format!("/v1/image-generations/{job_id}/cancel"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(repeat.get("status"), Some(&json!("cancelled")));
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);
    let (status, chat_view) = fx
        .call_json(
            Method::GET,
            &format!("/v1/chats/{chat}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{chat_view}");
    let messages = chat_view
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(
        messages.iter().any(|message| {
            message.get("id").and_then(Value::as_str) == Some(job_id.to_string().as_str())
                && message.get("role").and_then(Value::as_str) == Some("tool")
                && message.get("content").and_then(Value::as_str)
                    == Some("Image generation cancelled.")
        }),
        "{chat_view}"
    );
    Ok(())
}

#[tokio::test]
async fn quote_expiry_preflight_credit_denial_and_model_change_new_quote() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true, 1)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false, 2).await?;
    let chat = fx.create_chat(&fx.owner.token).await?;

    // Expired quote is refused before metering.
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    {
        let mut tx = fx
            .pool
            .begin_tenant(fx.tenant, Some(fx.owner.user_id))
            .await?;
        sqlx::query(
            "UPDATE image_generation_quotes SET expires_at = now() - INTERVAL '1 minute' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(quote_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, expired) =
        approve(&fx, chat, proposal_id, quote_id, "expired-key", json!({})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{expired}");
    assert_eq!(
        expired.pointer("/error/details/reason"),
        Some(&json!("quote_expired"))
    );
    assert_eq!(fx.job_count(fx.tenant).await?, 0);
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);

    // Changing the model in the approval body no longer re-quotes; the client must re-quote.
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let (status, stale) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        "changed-key",
        json!({"model": "tokenhub/hy-image-v3.5"}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(
        stale.pointer("/error/details/reason"),
        Some(&json!("quote_superseded"))
    );
    assert_eq!(fx.job_count(fx.tenant).await?, 0);
    let (status, requoted) = fx
        .call_json(
            Method::POST,
            &format!("/v1/image-generation-proposals/{proposal_id}/quotes"),
            Some(&fx.owner.token),
            Some(json!({"model": "tokenhub/hy-image-v3.5"})),
            Some("changed-requote-key"),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{requoted}");
    let requoted_id: Uuid =
        serde_json::from_value(requoted.get("quoteId").cloned().ok_or("quote id")?)?;
    let (status, changed) = approve(
        &fx,
        chat,
        proposal_id,
        requoted_id,
        "changed-key-2",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{changed}");
    assert_eq!(changed.get("reservedCredits"), Some(&json!(18)));
    let job_id: Uuid = serde_json::from_value(changed.get("id").cloned().ok_or("job id")?)?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let job_model: String = sqlx::query_scalar(
        "SELECT model_key FROM image_generation_jobs WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    let old_superseded: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT superseded_at FROM image_generation_quotes WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(quote_id)
    .fetch_one(tx.conn())
    .await?;
    let quote_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM image_generation_quotes WHERE tenant_id = $1 AND proposal_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(job_model, "tokenhub/hy-image-v3.5");
    assert!(old_superseded.is_some(), "old quote must be superseded");
    assert_eq!(quote_count, 2, "changed model forces a fresh quote row");
    let _ = fx
        .call_json(
            Method::POST,
            &format!("/v1/image-generations/{job_id}/cancel"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);

    // Insufficient credits denied with zero jobs and zero reservations.
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    {
        let mut tx = fx
            .pool
            .begin_tenant(fx.tenant, Some(fx.owner.user_id))
            .await?;
        sqlx::query("UPDATE credit_grants SET remaining_credits = 0 WHERE tenant_id = $1")
            .bind(fx.tenant.as_uuid())
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let (status, denied) =
        approve(&fx, chat, proposal_id, quote_id, "no-credit-key", json!({})).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(error_code(&denied), "insufficient_credits");
    assert_eq!(
        fx.job_count(fx.tenant).await?,
        1,
        "only the earlier job exists"
    );

    // Disabling the model during preflight also denies with no new job.
    {
        let mut tx = fx
            .pool
            .begin_tenant(fx.tenant, Some(fx.owner.user_id))
            .await?;
        sqlx::query(
            "UPDATE credit_grants SET remaining_credits = initial_credits WHERE tenant_id = $1",
        )
        .bind(fx.tenant.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, disable) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub/seedream-image-v5.5",
            Some(&fx.owner.token),
            Some(json!({"isEnabled": false})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{disable}");
    let (status, disabled) =
        approve(&fx, chat, proposal_id, quote_id, "disabled-key", json!({})).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{disabled}");
    assert_eq!(fx.job_count(fx.tenant).await?, 1);
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);
    Ok(())
}

#[tokio::test]
async fn concurrent_approvals_with_equal_and_different_keys_create_one_job() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true, 1)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;

    // Equal HTTP key: both callers replay one response and one job.
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let same_key = format!("same-{}", Uuid::now_v7());
    let barrier = Arc::new(Barrier::new(2));
    let mut futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..2 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let key = same_key.clone();
        futures.push(Box::pin(async move {
            let mut body = json!({
                "proposalId": proposal_id,
                "quoteId": quote_id,
                "applyOnSuccess": false
            });
            barrier.wait().await;
            let _ = &mut body;
            approve(fx_ref, chat, proposal_id, quote_id, &key, json!({})).await
        }));
    }
    let results = join_all(futures).await;
    let mut ids = Vec::new();
    for result in results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        assert_eq!(value.get("reservedCredits"), Some(&json!(30)));
        ids.push(
            value
                .get("id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        );
    }
    assert_eq!(ids.len(), 2);
    assert_eq!(ids.first(), ids.get(1), "same key replays one job: {ids:?}");
    assert_eq!(fx.job_count(fx.tenant).await?, 1);
    assert_eq!(fx.available_credits(fx.tenant).await?, 620, "one hold only");
    let first_proposal = proposal_id;
    let first_quote = quote_id;

    // Distinct HTTP keys on a second proposal also converge to one logical job.
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let barrier = Arc::new(Barrier::new(4));
    let mut futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for index in 0..4 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let key = format!("distinct-{index}-{}", Uuid::now_v7());
        futures.push(Box::pin(async move {
            barrier.wait().await;
            approve(fx_ref, chat, proposal_id, quote_id, &key, json!({})).await
        }));
    }
    let results = join_all(futures).await;
    let mut distinct_ids = Vec::new();
    for result in results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::ACCEPTED, "{value}");
        distinct_ids.push(
            value
                .get("id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        );
    }
    assert!(
        distinct_ids
            .iter()
            .all(|id| id.clone() == distinct_ids.first().cloned().flatten()),
        "different keys converge on one job: {distinct_ids:?}"
    );
    assert_eq!(fx.job_count(fx.tenant).await?, 2);
    assert_eq!(
        fx.available_credits(fx.tenant).await?,
        590,
        "one hold per logical job"
    );

    // Same key with a changed canonical payload conflicts with idempotency_conflict.
    let (status, conflict) = approve(
        &fx,
        chat,
        first_proposal,
        first_quote,
        &same_key,
        json!({"applyOnSuccess": true}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "idempotency_conflict");
    assert_eq!(fx.job_count(fx.tenant).await?, 2);
    Ok(())
}

#[tokio::test]
async fn tool_merges_tool_user_and_workspace_defaults() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true, 1)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false, 2).await?;
    let (status, admin) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub/seedream-image-v5.5",
            Some(&fx.owner.token),
            Some(json!({
                "defaultSettings": {"size": "1K", "background": "opaque", "seed": 11}
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{admin}");
    let (status, prefs) = fx
        .call_json(
            Method::PATCH,
            "/v1/me/personalization",
            Some(&fx.owner.token),
            Some(json!({
                "preferencesJson": {
                    "defaultImageModel": "tokenhub/hy-image-v3.5",
                    "imageGenerationSettings": {"seed": 22}
                }
            })),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{prefs}");
    let chat = fx.create_chat(&fx.owner.token).await?;

    // No explicit model/settings: user default model, workspace size, user seed wins over workspace.
    let args = json!({
        "purpose": "background",
        "prompt": "Batik pattern, soft paper texture",
        "aspectRatio": "16:9"
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "merge-1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Use my defaults")
        .await?;
    let (proposal_id, quote_id) = create_proposal_via_db(&fx, chat).await?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let (model, settings, max): (String, Value, i64) = sqlx::query_as(
        "SELECT p.model_key, p.settings_json, q.quoted_max_credits \
         FROM image_generation_proposals p \
         JOIN image_generation_quotes q \
           ON q.tenant_id = p.tenant_id AND q.proposal_id = p.id \
         WHERE p.tenant_id = $1 AND p.id = $2 AND q.id = $3",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .bind(quote_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(model, "tokenhub/hy-image-v3.5");
    assert_eq!(settings.get("size"), Some(&json!("1K")));
    assert_eq!(settings.get("seed"), Some(&json!(22)));
    assert_eq!(max, 10, "hy 1K placeholder rate");

    // Explicit tool settings override both user and workspace layers.
    let args = json!({
        "purpose": "background",
        "prompt": "Batik pattern, soft paper texture",
        "aspectRatio": "16:9",
        "settings": {"seed": 33, "size": "2K"}
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "merge-2",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Use explicit settings")
        .await?;
    let (proposal2, quote2) = create_proposal_via_db(&fx, chat).await?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let (model, settings, max): (String, Value, i64) = sqlx::query_as(
        "SELECT p.model_key, p.settings_json, q.quoted_max_credits \
         FROM image_generation_proposals p \
         JOIN image_generation_quotes q \
           ON q.tenant_id = p.tenant_id AND q.proposal_id = p.id \
         WHERE p.tenant_id = $1 AND p.id = $2 AND q.id = $3",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal2)
    .bind(quote2)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(model, "tokenhub/hy-image-v3.5");
    assert_eq!(settings.get("seed"), Some(&json!(33)));
    assert_eq!(settings.get("size"), Some(&json!("2K")));
    assert_eq!(max, 18);

    // Clear the user default: workspace default model and workspace default settings apply.
    let (status, cleared) = fx
        .call_json(
            Method::PUT,
            "/v1/me/preferences",
            Some(&fx.owner.token),
            Some(json!({"defaultImageModel": null})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    let (status, cleared_settings) = fx
        .call_json(
            Method::PATCH,
            "/v1/me/personalization",
            Some(&fx.owner.token),
            Some(json!({"preferencesJson": {"imageGenerationSettings": null}})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{cleared_settings}");
    let args = json!({
        "purpose": "background",
        "prompt": "Batim pattern, soft paper texture",
        "aspectRatio": "16:9"
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "merge-3",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Use workspace defaults")
        .await?;
    let (proposal3, quote3) = create_proposal_via_db(&fx, chat).await?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let (model, settings, max): (String, Value, i64) = sqlx::query_as(
        "SELECT p.model_key, p.settings_json, q.quoted_max_credits \
         FROM image_generation_proposals p \
         JOIN image_generation_quotes q \
           ON q.tenant_id = p.tenant_id AND q.proposal_id = p.id \
         WHERE p.tenant_id = $1 AND p.id = $2 AND q.id = $3",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal3)
    .bind(quote3)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(model, "tokenhub/seedream-image-v5.5");
    assert_eq!(settings.get("size"), Some(&json!("1K")));
    assert_eq!(settings.get("seed"), Some(&json!(11)));
    assert_eq!(max, 20);
    Ok(())
}
