//! P1 image-generation worker adaptation: stubbed TokenHub/OpenRouter adapters, async restart,
//! settlement caps, timeout reconciliation, cancel race, no silent fallback and On-Premise usage.
use crate::image_generation_support::*;

use std::sync::Arc;

use agents_runtime::image_generation::{
    BoxFuture, ImageDispatchOutcome, ImagePollOutcome, ImageProviderError, ImageProviderImage,
    ImageProviderPort, ImageUsage,
};
use agents_worker::image_generation::{
    ImageJobRunOutcome, drain_tenant_jobs, process_next_job_for_tenant,
};
use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify};
use uuid::Uuid;

#[tokio::test]
async fn tokenhub_seedream_sync_downloads_once_and_settles_quoted_credits() -> TestResult {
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
        json!({"size": "2K", "background": "opaque", "seed": null}),
    )
    .await?;
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "sync-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let png = tiny_png();
    let transport = Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-seedream-response.json")
                .to_owned(),
        ),
        StubReply::Image(png.clone(), "image/png".to_owned()),
    ]));
    let provider = provider(Arc::clone(&transport));
    let outcomes = drain_tenant_jobs(&fx.pool, fx.tenant, provider.as_ref(), 4).await?;
    assert_eq!(
        outcomes,
        vec![ImageJobRunOutcome::Succeeded {
            asset_id: outcomes
                .first()
                .and_then(|outcome| match outcome {
                    ImageJobRunOutcome::Succeeded { asset_id, .. } => Some(*asset_id),
                    _ => None,
                })
                .unwrap_or_default(),
            charged_credits: 30,
        }]
    );
    let captured = transport.captured();
    assert_eq!(captured.len(), 2, "API request plus one result download");
    let api_request = captured.first().cloned().ok_or("api request")?;
    assert_eq!(api_request.method, "POST");
    assert_eq!(
        api_request.url,
        "https://tokenhub-intl.tencentcloudmaas.com/v1/images/generations"
    );
    assert!(
        api_request
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer test-tokenhub-key")
    );
    let expected_body: Value = serde_json::from_str(include_str!(
        "../../../agents-runtime/tests/golden/image-generation-tokenhub-seedream-request.json"
    ))?;
    let actual_body: Value =
        serde_json::from_slice(api_request.body.as_deref().unwrap_or_default())?;
    assert_eq!(actual_body, expected_body, "golden seedream request");
    let download = captured.get(1).cloned().ok_or("download")?;
    assert_eq!(download.method, "GET");
    assert_eq!(
        download.url,
        "https://cdn.tokenhub.example/generated/seedream.png"
    );
    assert!(
        download.headers.is_empty(),
        "result URL is fetched without provider credentials"
    );

    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "succeeded");
    assert_eq!(charged, Some(30));
    let asset_id = asset_id.ok_or("asset id")?;
    assert_eq!(fx.available_credits(fx.tenant).await?, 620);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let asset: (Vec<u8>, String, Uuid) = sqlx::query_as(
        "SELECT bytes, mime_type, chat_id FROM image_generation_stub_assets \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(asset.0, png);
    assert_eq!(asset.1, "image/png");
    assert_eq!(asset.2, chat);
    let usage: Vec<(String, i64)> = sqlx::query_as(
        "SELECT purpose, output_tokens FROM usage_events \
         WHERE tenant_id = $1 AND catalog_model = 'tokenhub/seedream-image-v5.5'",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(usage, vec![("image_generation".to_owned(), 0)]);
    let reservation_status: String = sqlx::query_scalar(
        "SELECT status FROM credit_reservations WHERE tenant_id = $1 AND run_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(reservation_status, "settled");
    let (status, view) = fx
        .call_json(
            Method::GET,
            &format!("/v1/image-generations/{job_id}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view.get("assetId"), Some(&json!(asset_id)));
    assert_eq!(view.get("chargedCredits"), Some(&json!(30)));
    assert_eq!(view.get("retryAfterMs"), Some(&Value::Null));
    Ok(())
}

#[tokio::test]
async fn openrouter_decodes_base64_and_settles_reported_tokens_capped() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("openrouter/google/gemini-3.1-flash-image", true, 1)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let args = json!({
        "purpose": "background",
        "prompt": "Editorial hero illustration of a knowledge workspace",
        "aspectRatio": "16:9",
        "model": "openrouter/google/gemini-3.1-flash-image",
        "settings": {"size": "2K", "background": "opaque", "seed": null},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "or-1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Propose an editorial hero")
        .await?;
    let (proposal_id, quote_id) = create_proposal_via_db(&fx, chat).await?;
    let (status, created) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        "openrouter-key",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("reservedCredits"), Some(&json!(7)));
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![StubReply::Json(
        include_str!(
            "../../../agents-runtime/tests/golden/image-generation-openrouter-response.json"
        )
        .to_owned(),
    )]));
    let provider = provider(Arc::clone(&transport));
    let outcome = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("job outcome")?;
    assert_eq!(
        outcome,
        ImageJobRunOutcome::Succeeded {
            asset_id: match outcome {
                ImageJobRunOutcome::Succeeded { asset_id, .. } => asset_id,
                _ => Uuid::nil(),
            },
            charged_credits: 1,
        }
    );
    let captured = transport.captured();
    assert_eq!(captured.len(), 1, "OpenRouter returns inline base64");
    let request = captured.first().cloned().ok_or("request")?;
    assert_eq!(request.url, "https://openrouter.ai/api/v1/chat/completions");
    let expected_body: Value = serde_json::from_str(include_str!(
        "../../../agents-runtime/tests/golden/image-generation-openrouter-request.json"
    ))?;
    let actual_body: Value = serde_json::from_slice(request.body.as_deref().unwrap_or_default())?;
    assert_eq!(actual_body, expected_body, "golden openrouter request");
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "succeeded");
    assert_eq!(
        charged,
        Some(1),
        "reported 128 tokens settle below the 7-credit quote"
    );
    assert!(asset_id.is_some());
    assert_eq!(fx.available_credits(fx.tenant).await?, 649);
    Ok(())
}

#[tokio::test]
async fn kling_async_resumes_on_stored_task_id_without_resubmitting() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/kling-image-v4", true, 1).await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let args = json!({
        "purpose": "background",
        "prompt": "Photographic product shot on a sunlit wooden table",
        "aspectRatio": "16:9",
        "model": "tokenhub/kling-image-v4",
        "settings": {"size": "2K", "background": "opaque", "seed": 7},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "kling-1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Propose photographic shot")
        .await?;
    let (proposal_id, quote_id) = create_proposal_via_db(&fx, chat).await?;
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "kling-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("reservedCredits"), Some(&json!(25)));
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let png = tiny_png();
    let transport = Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-kling-submit-response.json")
                .to_owned(),
        ),
        StubReply::Json(
            json!({"code": 0, "data": {"task_id": "kling-task-0001", "task_status": "processing"}})
                .to_string(),
        ),
    ]));
    let provider = provider(Arc::clone(&transport));
    let first = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("first outcome")?;
    assert_eq!(first, ImageJobRunOutcome::Pending);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let stored: (String, Option<String>, String) = sqlx::query_as(
        "SELECT status, provider_task_id, provider_state \
         FROM image_generation_jobs WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    sqlx::query(
        "UPDATE image_generation_jobs SET next_poll_at = now() - INTERVAL '1 second' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(stored.0, "running");
    assert_eq!(stored.1.as_deref(), Some("kling-task-0001"));
    assert_eq!(stored.2, "submitted");
    assert_eq!(transport.captured().len(), 2, "submit + first poll");
    let submit = transport.captured().first().cloned().ok_or("submit")?;
    let expected_submit: Value = serde_json::from_str(include_str!(
        "../../../agents-runtime/tests/golden/image-generation-tokenhub-kling-submit-request.json"
    ))?;
    let actual_submit: Value = serde_json::from_slice(submit.body.as_deref().unwrap_or_default())?;
    assert_eq!(
        actual_submit, expected_submit,
        "golden kling submit request"
    );

    // Simulate a restarted worker: it resumes polling the stored task ID and never resubmits.
    transport.push(StubReply::Json(
        include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-kling-poll-response.json")
            .to_owned(),
    ));
    transport.push(StubReply::Image(png, "image/png".to_owned()));
    let second = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("second outcome")?;
    assert!(
        matches!(
            second,
            ImageJobRunOutcome::Succeeded {
                charged_credits: 25,
                ..
            }
        ),
        "{second:?}"
    );
    let captured = transport.captured();
    assert_eq!(
        captured.len(),
        4,
        "submit, first poll, resumed poll, download"
    );
    let post_count = captured
        .iter()
        .filter(|request| request.method == "POST")
        .count();
    assert_eq!(post_count, 1, "no second submission after restart");
    let resumed_poll = captured.get(2).cloned().ok_or("poll")?;
    assert_eq!(resumed_poll.method, "GET");
    assert_eq!(
        resumed_poll.url,
        "https://tokenhub-intl.tencentcloudmaas.com/v1/images/generations/tasks/kling-task-0001"
    );
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "succeeded");
    assert_eq!(charged, Some(25));
    assert!(asset_id.is_some());
    Ok(())
}

#[tokio::test]
async fn sync_timeout_reconciles_then_fails_closed_without_redispatch() -> TestResult {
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
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "timeout-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![StubReply::Error(
        ImageProviderError::timeout(),
    )]));
    let provider = provider(Arc::clone(&transport));
    let first = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("first outcome")?;
    assert_eq!(first, ImageJobRunOutcome::Reconciling);
    assert_eq!(transport.captured().len(), 1);
    assert_eq!(
        fx.available_credits(fx.tenant).await?,
        620,
        "hold remains while reconciling"
    );
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let state: (String, String, bool) = sqlx::query_as(
        "SELECT status, provider_state, reconcile_deadline IS NOT NULL \
         FROM image_generation_jobs WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(state, ("running".to_owned(), "ambiguous".to_owned(), true));
    sqlx::query(
        "UPDATE image_generation_jobs SET reconcile_deadline = now() - INTERVAL '1 second' \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    let second = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("second outcome")?;
    assert_eq!(
        second,
        ImageJobRunOutcome::Failed {
            code: "reconciliation_deadline_exceeded".to_owned()
        }
    );
    assert_eq!(
        transport.captured().len(),
        1,
        "never blindly redispatch a paid request"
    );
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "failed");
    assert_eq!(charged, Some(0));
    assert_eq!(asset_id, None);
    assert_eq!(
        fx.available_credits(fx.tenant).await?,
        650,
        "hold fully released"
    );
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let review: bool = sqlx::query_scalar(
        "SELECT provider_cost_review FROM image_generation_jobs \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(review, "ambiguous timeout flags provider cost for review");
    Ok(())
}

struct BlockingProvider {
    started: Arc<Notify>,
    release: Arc<Notify>,
    image: ImageProviderImage,
}

impl ImageProviderPort for BlockingProvider {
    fn dispatch<'a>(
        &'a self,
        _request: &'a agents_runtime::image_generation::ImageAdapterRequest,
    ) -> BoxFuture<'a, Result<ImageDispatchOutcome, ImageProviderError>> {
        Box::pin(async move {
            let _ = &self.started;
            self.started.notify_one();
            self.release.notified().await;
            Ok(ImageDispatchOutcome::Completed(self.image.clone()))
        })
    }

    fn poll<'a>(
        &'a self,
        _request: &'a agents_runtime::image_generation::ImageAdapterRequest,
        _task_id: &'a str,
    ) -> BoxFuture<'a, Result<ImagePollOutcome, ImageProviderError>> {
        Box::pin(async { Err(ImageProviderError::invalid_request("unexpected_poll")) })
    }
}

#[tokio::test]
async fn cancel_races_success_leaving_one_terminal_outcome_and_no_double_settlement() -> TestResult
{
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
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "race-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Arc::new(BlockingProvider {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
        image: ImageProviderImage {
            bytes: tiny_png(),
            mime: "image/png".to_owned(),
            usage: ImageUsage {
                output_tokens: None,
                images: 1,
            },
        },
    });
    let pool = fx.pool.clone();
    let provider_for_worker = Arc::clone(&provider);
    let tenant = fx.tenant;
    let worker = tokio::spawn(async move {
        process_next_job_for_tenant(&pool, tenant, provider_for_worker.as_ref()).await
    });
    started.notified().await;
    let barrier = Arc::new(Barrier::new(2));
    let cancel_future: TestFut<'_, TestResult<(StatusCode, Value)>> = {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .call_json(
                    Method::POST,
                    &format!("/v1/image-generations/{job_id}/cancel"),
                    Some(&fx_ref.owner.token),
                    None,
                    None,
                )
                .await
        })
    };
    let release_future: TestFut<'_, ()> = {
        let barrier = Arc::clone(&barrier);
        let release = Arc::clone(&release);
        Box::pin(async move {
            barrier.wait().await;
            tokio::task::yield_now().await;
            release.notify_one();
        })
    };
    let cancel_fut: TestFut<'_, TestResult<(StatusCode, Value)>> = cancel_future;
    let release_as_http: TestFut<'_, TestResult<(StatusCode, Value)>> = Box::pin(async move {
        release_future.await;
        Ok((StatusCode::OK, Value::Null))
    });
    let results = join_all(vec![cancel_fut, release_as_http]).await;
    let cancel_result = match results.into_iter().next() {
        Some(result) => result?,
        None => return Err("missing cancel result".into()),
    };
    assert_eq!(cancel_result.0, StatusCode::OK, "{:?}", cancel_result.1);
    assert!(
        matches!(
            cancel_result.1.get("status").and_then(Value::as_str),
            Some("cancelled" | "succeeded")
        ),
        "{}",
        cancel_result.1
    );
    let worker_outcome = worker.await??;
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    let available = fx.available_credits(fx.tenant).await?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let reservation: (String, i64) = sqlx::query_as(
        "SELECT status, settled_credits FROM credit_reservations \
         WHERE tenant_id = $1 AND run_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    let assets: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM image_generation_stub_assets WHERE tenant_id = $1",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    let usages: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM usage_events WHERE tenant_id = $1 AND purpose = 'image_generation'",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(
        matches!(status.as_str(), "succeeded" | "cancelled"),
        "exactly one terminal outcome: {status}"
    );
    assert!(available >= 0, "no negative balance");
    if status == "cancelled" {
        assert_eq!(charged, Some(0));
        assert_eq!(asset_id, None);
        assert_eq!(available, 650);
        assert_eq!(assets, 0);
        assert_eq!(usages, 0);
        assert_eq!(reservation.0, "released");
        assert_eq!(reservation.1, 0);
        assert!(matches!(
            worker_outcome,
            Some(ImageJobRunOutcome::Superseded)
        ));
    } else {
        assert_eq!(charged, Some(30));
        assert!(asset_id.is_some());
        assert_eq!(available, 620);
        assert_eq!(assets, 1);
        assert_eq!(usages, 1);
        assert_eq!(reservation.0, "settled");
        assert_eq!(reservation.1, 30);
    }
    Ok(())
}

#[tokio::test]
async fn model_failure_and_disabling_during_job_never_switch_provider() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true, 1)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false, 2).await?;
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
        approve(&fx, chat, proposal_id, quote_id, "fail-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let first_job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![StubReply::Error(
        ImageProviderError::http_status(500),
    )]));
    let first_provider = provider(Arc::clone(&transport));
    let outcome = process_next_job_for_tenant(&fx.pool, fx.tenant, first_provider.as_ref())
        .await?
        .ok_or("outcome")?;
    assert_eq!(
        outcome,
        ImageJobRunOutcome::Failed {
            code: "provider_failed".to_owned()
        }
    );
    let captured = transport.captured();
    assert_eq!(captured.len(), 1);
    assert_eq!(
        captured.first().map(|request| request.url.as_str()),
        Some("https://tokenhub-intl.tencentcloudmaas.com/v1/images/generations"),
        "failed model never falls through to another provider"
    );
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);

    // Disable the chosen model while an async job is in flight: the result fails closed.
    fx.enable_model("tokenhub/kling-image-v4", false, 3).await?;
    let args = json!({
        "purpose": "background",
        "prompt": "Photographic product shot on a sunlit wooden table",
        "aspectRatio": "16:9",
        "model": "tokenhub/kling-image-v4",
        "settings": {"size": "2K", "background": "opaque", "seed": 7},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "kling-disable-1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Propose photographic shot")
        .await?;
    let (proposal_id, quote_id) = create_proposal_via_db(&fx, chat).await?;
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "disable-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let kling_job: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-kling-submit-response.json")
                .to_owned(),
        ),
        StubReply::Json(
            json!({"code": 0, "data": {"task_id": "kling-task-0001", "task_status": "processing"}})
                .to_string(),
        ),
    ]));
    let kling_provider = provider(Arc::clone(&transport));
    let first = process_next_job_for_tenant(&fx.pool, fx.tenant, kling_provider.as_ref())
        .await?
        .ok_or("first")?;
    assert_eq!(first, ImageJobRunOutcome::Pending);
    let (status, disable) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub/kling-image-v4",
            Some(&fx.owner.token),
            Some(json!({"isEnabled": false})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{disable}");
    {
        let mut tx = fx
            .pool
            .begin_tenant(fx.tenant, Some(fx.owner.user_id))
            .await?;
        sqlx::query(
            "UPDATE image_generation_jobs SET next_poll_at = now() - INTERVAL '1 second' \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(kling_job)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    transport.push(StubReply::Json(
        include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-kling-poll-response.json")
            .to_owned(),
    ));
    transport.push(StubReply::Image(tiny_png(), "image/png".to_owned()));
    let second = process_next_job_for_tenant(&fx.pool, fx.tenant, kling_provider.as_ref())
        .await?
        .ok_or("second")?;
    assert_eq!(
        second,
        ImageJobRunOutcome::Failed {
            code: "model_disabled".to_owned()
        }
    );
    let (status, charged, asset_id) = job_row(&fx, kling_job).await?;
    assert_eq!(status, "failed");
    assert_eq!(charged, Some(0));
    assert_eq!(asset_id, None);
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);
    let captured = transport.captured();
    assert!(
        captured
            .iter()
            .all(|request| !request.url.contains("/hy-image/")),
        "no silent fallback request"
    );
    let _ = first_job;
    Ok(())
}

#[tokio::test]
async fn onprem_job_records_usage_without_charging_credits() -> TestResult {
    let Some(fx) = Fixture::new(false).await? else {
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
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "onprem-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("reservedCredits"), Some(&json!(0)));
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-seedream-response.json")
                .to_owned(),
        ),
        StubReply::Image(tiny_png(), "image/png".to_owned()),
    ]));
    let provider = provider(Arc::clone(&transport));
    let outcome = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("outcome")?;
    assert!(matches!(
        outcome,
        ImageJobRunOutcome::Succeeded {
            charged_credits: 0,
            ..
        }
    ));
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "succeeded");
    assert_eq!(charged, Some(0));
    assert!(asset_id.is_some());
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let usages: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM usage_events WHERE tenant_id = $1 AND purpose = 'image_generation'",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(usages, 1);
    Ok(())
}

#[tokio::test]
async fn tokenhub_hunyuan_sync_maps_fields_and_matches_golden_fixture() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/hy-image-v3.5", true, 1).await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let args = json!({
        "purpose": "logo_plate",
        "prompt": "Batik pattern logo plate with a transparent margin",
        "aspectRatio": "1:1",
        "model": "tokenhub/hy-image-v3.5",
        "settings": {
            "size": "2K",
            "background": "opaque",
            "seed": 42,
            "negativePrompt": "blur, watermark"
        }
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "hunyuan-1",
        "generate_image",
        &args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Propose a logo plate")
        .await?;
    let (proposal_id, quote_id) = create_proposal_via_db(&fx, chat).await?;
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "hunyuan-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("reservedCredits"), Some(&json!(18)));
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-hunyuan-response.json")
                .to_owned(),
        ),
        StubReply::Image(tiny_png(), "image/png".to_owned()),
    ]));
    let provider = provider(Arc::clone(&transport));
    let outcome = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("outcome")?;
    assert!(matches!(
        outcome,
        ImageJobRunOutcome::Succeeded {
            charged_credits: 18,
            ..
        }
    ));
    let captured = transport.captured();
    assert_eq!(captured.len(), 2);
    let request = captured.first().cloned().ok_or("request")?;
    assert_eq!(
        request.url,
        "https://tokenhub-intl.tencentcloudmaas.com/v1/images/generations/hunyuan"
    );
    let expected: Value = serde_json::from_str(include_str!(
        "../../../agents-runtime/tests/golden/image-generation-tokenhub-hunyuan-request.json"
    ))?;
    let actual: Value = serde_json::from_slice(request.body.as_deref().unwrap_or_default())?;
    assert_eq!(actual, expected, "golden hunyuan request");
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "succeeded");
    assert_eq!(charged, Some(18));
    assert!(asset_id.is_some());
    assert_eq!(fx.available_credits(fx.tenant).await?, 632);
    Ok(())
}

#[tokio::test]
async fn cancel_after_success_returns_succeeded_without_refund() -> TestResult {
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
    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "settled-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!("../../../agents-runtime/tests/golden/image-generation-tokenhub-seedream-response.json")
                .to_owned(),
        ),
        StubReply::Image(tiny_png(), "image/png".to_owned()),
    ]));
    let provider = provider(Arc::clone(&transport));
    let outcome = process_next_job_for_tenant(&fx.pool, fx.tenant, provider.as_ref())
        .await?
        .ok_or("outcome")?;
    assert!(matches!(
        outcome,
        ImageJobRunOutcome::Succeeded {
            charged_credits: 30,
            ..
        }
    ));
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
    assert_eq!(cancelled.get("status"), Some(&json!("succeeded")));
    assert_eq!(cancelled.get("chargedCredits"), Some(&json!(30)));
    assert!(
        cancelled
            .get("assetId")
            .is_some_and(|value| !value.is_null())
    );
    assert_eq!(fx.available_credits(fx.tenant).await?, 620);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let reservation: (String, i64) = sqlx::query_as(
        "SELECT status, settled_credits FROM credit_reservations \
         WHERE tenant_id = $1 AND run_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(reservation, ("settled".to_owned(), 30));
    Ok(())
}
