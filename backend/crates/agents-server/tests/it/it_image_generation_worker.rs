//! P1 image-generation worker adaptation: stubbed TokenHub/OpenRouter adapters, async restart,
//! settlement caps, timeout reconciliation, cancel race, no silent fallback and On-Premise usage.
use crate::image_generation_support::*;

use std::sync::Arc;

use agents_runtime::image_generation::{
    BoxFuture, ImageDispatchOutcome, ImagePollOutcome, ImageProviderError, ImageProviderImage,
    ImageProviderPort, ImageUsage,
};
use agents_worker::image_generation::{ImageJobRunOutcome, process_next_job_for_tenant};
use axum::http::{Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::{Barrier, Notify};
use uuid::Uuid;

#[tokio::test]
async fn tokenhub_seedream_sync_downloads_once_and_settles_quoted_credits() -> TestResult {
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
    let staged = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
        .await?
        .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let settled = settle_generation(&fx, provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
    assert!(
        matches!(
            settled,
            ImageJobRunOutcome::Succeeded {
                charged_credits: 30,
                ..
            }
        ),
        "{settled:?}"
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
    let asset: (String, String, Uuid, String, String, String) = sqlx::query_as(
        "SELECT origin_kind, source_kind, created_by_user_id, source_mime, status, label \
         FROM assets WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(asset.0, "generated");
    assert_eq!(asset.1, "generated");
    assert_eq!(asset.2, fx.owner.user_id.as_uuid());
    assert_eq!(asset.3, "image/png");
    assert_eq!(asset.4, "ready");
    assert!(!asset.5.is_empty());
    let binding: (Uuid, Uuid, String) = sqlx::query_as(
        "SELECT chat_id, message_id, allowed_use FROM asset_bindings \
         WHERE tenant_id = $1 AND asset_id = $2 AND scope_kind = 'chat_message' \
           AND revoked_at IS NULL",
    )
    .bind(fx.tenant.as_uuid())
    .bind(asset_id)
    .fetch_one(tx.conn())
    .await?;
    assert_eq!(binding, (chat, job_id, "place".to_owned()));
    let renditions: Vec<(String, i32, i32)> = sqlx::query_as(
        "SELECT variant, width, height FROM asset_renditions \
         WHERE tenant_id = $1 AND asset_id = $2 ORDER BY variant",
    )
    .bind(fx.tenant.as_uuid())
    .bind(asset_id)
    .fetch_all(tx.conn())
    .await?;
    assert_eq!(
        renditions,
        vec![
            ("canonical".to_owned(), 1, 1),
            ("thumbnail".to_owned(), 1, 1)
        ]
    );
    let source_digest: String =
        sqlx::query_scalar("SELECT source_sha256 FROM assets WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant.as_uuid())
            .bind(asset_id)
            .fetch_one(tx.conn())
            .await?;
    assert_eq!(
        source_digest,
        agents_worker::image_generation::sha256_hex(&png)
    );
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
    assert_eq!(
        view.get("assetThumbnailUrl"),
        Some(&json!(format!("/v1/assets/{asset_id}/thumbnail")))
    );
    assert_eq!(view.get("chargedCredits"), Some(&json!(30)));
    assert_eq!(view.get("retryAfterMs"), Some(&Value::Null));
    let (status, assets) = fx
        .call_json(
            Method::GET,
            &format!("/v1/chats/{chat}/assets"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{assets}");
    assert!(
        assets
            .get("data")
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == json!(asset_id)
                && row["origin"] == json!("generated")
                && row["status"] == json!("ready"))),
        "{assets}"
    );
    Ok(())
}

#[tokio::test]
async fn openrouter_decodes_base64_and_settles_reported_tokens_capped() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("openrouter/google/gemini-3.1-flash-image", true)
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
    use base64::Engine as _;
    let png = tiny_png();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&png);
    let response = json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": [],
                "images": [{
                    "type": "image_url",
                    "image_url": {"url": format!("data:image/png;base64,{encoded}")}
                }]
            }
        }],
        "usage": {"output_tokens": 128}
    })
    .to_string();
    let transport = Arc::new(StubHttpTransport::new(vec![StubReply::Json(response)]));
    let provider = provider(Arc::clone(&transport));
    let staged = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
        .await?
        .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let outcome = settle_generation(&fx, provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
    assert!(
        matches!(
            outcome,
            ImageJobRunOutcome::Succeeded {
                charged_credits: 1,
                ..
            }
        ),
        "{outcome:?}"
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
    fx.enable_model("tokenhub/kling-image-v4", true).await?;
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
    let first = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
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
    let second = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
        .await?
        .ok_or("second outcome")?;
    assert_eq!(second, ImageJobRunOutcome::Finalizing);
    let settled = settle_generation(&fx, provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
    assert!(
        matches!(
            settled,
            ImageJobRunOutcome::Succeeded {
                charged_credits: 25,
                ..
            }
        ),
        "{settled:?}"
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
        approve(&fx, chat, proposal_id, quote_id, "timeout-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = Arc::new(StubHttpTransport::new(vec![StubReply::Error(
        ImageProviderError::timeout(),
    )]));
    let provider = provider(Arc::clone(&transport));
    let first = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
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
    let second = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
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
    let store = fx.store.clone();
    let provider_for_worker = Arc::clone(&provider);
    let tenant = fx.tenant;
    let worker = tokio::spawn(async move {
        process_next_job_for_tenant(&pool, &store, tenant, provider_for_worker.as_ref()).await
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
        "SELECT COUNT(*) FROM assets WHERE tenant_id = $1 AND source_kind = 'generated'",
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
    assert_eq!(status, "cancelled", "cancellation must win this race");
    assert_eq!(charged, Some(0));
    assert_eq!(asset_id, None);
    assert_eq!(available, 650);
    assert_eq!(
        assets, 0,
        "no visible generated asset survives cancellation"
    );
    assert_eq!(usages, 0);
    assert_eq!(reservation.0, "released");
    assert_eq!(reservation.1, 0);
    assert!(
        matches!(
            worker_outcome,
            Some(ImageJobRunOutcome::Superseded | ImageJobRunOutcome::Finalizing)
        ),
        "{worker_outcome:?}"
    );
    Ok(())
}

#[tokio::test]
async fn model_failure_and_disabling_during_job_never_switch_provider() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false).await?;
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
    let outcome =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, first_provider.as_ref())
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
    fx.enable_model("tokenhub/kling-image-v4", false).await?;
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
    let first =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, kling_provider.as_ref())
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
    let second =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, kling_provider.as_ref())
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
    let staged = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
        .await?
        .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let outcome = settle_generation(&fx, provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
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
    fx.enable_model("tokenhub/hy-image-v3.5", true).await?;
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
    let staged = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
        .await?
        .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let outcome = settle_generation(&fx, provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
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
    let staged = process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, provider.as_ref())
        .await?
        .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let outcome = settle_generation(&fx, provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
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

fn seedream_provider_transport(png: Vec<u8>) -> Arc<StubHttpTransport> {
    Arc::new(StubHttpTransport::new(vec![
        StubReply::Json(
            include_str!(
                "../../../agents-runtime/tests/golden/image-generation-tokenhub-seedream-response.json"
            )
            .to_owned(),
        ),
        StubReply::Image(png, "image/png".to_owned()),
    ]))
}

#[tokio::test]
async fn generated_asset_thumbnail_is_owner_only_across_users_and_tenants_and_promotes()
-> TestResult {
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
    let (status, created) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        "owner-asset-key",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = seedream_provider_transport(tiny_png());
    let image_provider = provider(Arc::clone(&transport));
    let staged =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, image_provider.as_ref())
            .await?
            .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let settled = settle_generation(&fx, image_provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
    assert!(
        matches!(
            settled,
            ImageJobRunOutcome::Succeeded {
                charged_credits: 30,
                ..
            }
        ),
        "{settled:?}"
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
    let asset_id: Uuid = serde_json::from_value(done.get("assetId").cloned().ok_or("asset id")?)?;
    assert_eq!(
        done.get("assetThumbnailUrl"),
        Some(&json!(format!("/v1/assets/{asset_id}/thumbnail")))
    );

    // Owner positive control: details, thumbnail and canonical output all serve the real asset.
    let (status, detail) = fx
        .call_json(
            Method::GET,
            &format!("/v1/assets/{asset_id}"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail.get("origin"), Some(&json!("generated")));
    assert_eq!(detail.get("status"), Some(&json!("ready")));
    assert_eq!(
        detail.get("thumbnailUrl"),
        Some(&json!(format!("/v1/assets/{asset_id}/thumbnail")))
    );
    let (status, headers, thumb) = fx
        .raw_bytes(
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
    assert!(thumb.starts_with(b"\x89PNG"), "thumbnail must be PNG");
    let (status, _, canonical) = fx
        .raw_bytes(
            Method::GET,
            &format!("/v1/image-generations/{job_id}/output"),
            &fx.owner.token,
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(canonical.starts_with(b"\x89PNG"), "canonical must be PNG");

    // Same-tenant peer and cross-tenant outsider receive 404 everywhere.
    for denied in [&fx.member.token, &fx.outsider.token] {
        let (status, _, bytes) = fx
            .raw_bytes(
                Method::GET,
                &format!("/v1/assets/{asset_id}/thumbnail"),
                denied,
            )
            .await?;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "thumbnail must be owner only"
        );
        assert!(!bytes.starts_with(b"\x89PNG"));
        let (status, detail) = fx
            .call_json(
                Method::GET,
                &format!("/v1/assets/{asset_id}"),
                Some(denied),
                None,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{detail}");
        let (status, _, bytes) = fx
            .raw_bytes(
                Method::GET,
                &format!("/v1/image-generations/{job_id}/output"),
                denied,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "output must be owner only");
        assert!(!bytes.starts_with(b"\x89PNG"));
    }

    // Existing asset-service promotion flow works for the generated asset with its confirm token.
    let (status, project) = fx
        .call_json(
            Method::POST,
            "/v1/projects",
            Some(&fx.owner.token),
            Some(json!({"name": "Generated promo"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    let project_id: Uuid = serde_json::from_value(project.get("id").cloned().ok_or("project id")?)?;
    let (status, challenge) = fx
        .call_json(
            Method::POST,
            &format!("/v1/projects/{project_id}/assets"),
            Some(&fx.owner.token),
            Some(json!({"assetId": asset_id})),
            Some("generated-promo-confirm"),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{challenge}");
    assert_eq!(
        challenge.pointer("/error/code"),
        Some(&json!("approval_required"))
    );
    let confirm = challenge
        .pointer("/error/details/confirmToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or("confirmToken missing")?
        .to_owned();
    let (status, promoted) = fx
        .call_json(
            Method::POST,
            &format!("/v1/projects/{project_id}/assets"),
            Some(&fx.owner.token),
            Some(json!({"assetId": asset_id, "confirmToken": confirm})),
            Some("generated-promo-confirmed"),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{promoted}");
    assert_eq!(promoted.get("origin"), Some(&json!("project")));
    assert_eq!(promoted.get("status"), Some(&json!("ready")));
    let promoted_id: Uuid =
        serde_json::from_value(promoted.get("id").cloned().ok_or("promoted id")?)?;
    assert_ne!(promoted_id, asset_id);
    Ok(())
}

#[tokio::test]
async fn cancellation_before_provider_completion_leaves_no_visible_asset() -> TestResult {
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
    let (status, created) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        "cancel-before-key",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let image_provider = Arc::new(BlockingProvider {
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
    let store = fx.store.clone();
    let tenant = fx.tenant;
    let provider_for_worker = Arc::clone(&image_provider);
    let worker = tokio::spawn(async move {
        process_next_job_for_tenant(&pool, &store, tenant, provider_for_worker.as_ref()).await
    });
    started.notified().await;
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
    release.notify_one();
    let outcome = worker.await??;
    assert_eq!(outcome, Some(ImageJobRunOutcome::Superseded));
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "cancelled");
    assert_eq!(charged, Some(0));
    assert_eq!(asset_id, None);
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let assets: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM assets WHERE tenant_id = $1 AND source_kind = 'generated'",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    let sources: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM asset_generated_sources WHERE tenant_id = $1")
            .bind(fx.tenant.as_uuid())
            .fetch_one(tx.conn())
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
    assert_eq!(assets, 0);
    assert_eq!(sources, 0);
    assert_eq!(reservation, ("released".to_owned(), 0));
    let (status, listed) = fx
        .call_json(
            Method::GET,
            &format!("/v1/chats/{chat}/assets"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed.get("data").and_then(Value::as_array).map(Vec::len),
        Some(0)
    );
    Ok(())
}

#[tokio::test]
async fn cancellation_during_finalizing_deletes_the_staged_asset() -> TestResult {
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
    let (status, created) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        "cancel-finalize-key",
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = seedream_provider_transport(tiny_png());
    let image_provider = provider(Arc::clone(&transport));
    let staged =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, image_provider.as_ref())
            .await?
            .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let pending: Vec<(String, String)> = sqlx::query_as(
        "SELECT id::text, status FROM assets \
         WHERE tenant_id = $1 AND source_kind = 'generated'",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending.first().map(|row| row.1.as_str()), Some("pending"));
    assert_eq!(
        fx.available_credits(fx.tenant).await?,
        620,
        "hold stays while finalizing"
    );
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
    assert_eq!(cancelled.get("assetId"), Some(&Value::Null));
    drain_asset_jobs(&fx, fx.tenant).await?;
    assert!(
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, image_provider.as_ref())
            .await?
            .is_none(),
        "cancelled job is never finalized"
    );
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "cancelled");
    assert_eq!(charged, Some(0));
    assert_eq!(asset_id, None);
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let assets: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM assets WHERE tenant_id = $1 AND source_kind = 'generated'",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(assets, 0, "staged asset must be deleted on cancel");
    let (status, listed) = fx
        .call_json(
            Method::GET,
            &format!("/v1/chats/{chat}/assets"),
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(
        listed.get("data").and_then(Value::as_array).map(Vec::len),
        Some(0)
    );
    Ok(())
}

#[tokio::test]
async fn permanent_normalization_failure_releases_hold_and_never_charges() -> TestResult {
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
        approve(&fx, chat, proposal_id, quote_id, "bad-image-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let transport = seedream_provider_transport(b"not an image".to_vec());
    let image_provider = provider(Arc::clone(&transport));
    let staged =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, image_provider.as_ref())
            .await?
            .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    assert_eq!(
        fx.available_credits(fx.tenant).await?,
        620,
        "hold stays pending normalization"
    );
    let settled = settle_generation(&fx, image_provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
    assert_eq!(
        settled,
        ImageJobRunOutcome::Failed {
            code: "unsupported_media_type".to_owned()
        }
    );
    let (status, charged, asset_id) = job_row(&fx, job_id).await?;
    assert_eq!(status, "failed");
    assert_eq!(charged, Some(0), "an unusable image is never charged");
    assert_eq!(asset_id, None);
    assert_eq!(fx.available_credits(fx.tenant).await?, 650);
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
        "SELECT COUNT(*) FROM assets WHERE tenant_id = $1 AND source_kind = 'generated'",
    )
    .bind(fx.tenant.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    let usages: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM usage_events \
         WHERE tenant_id = $1 AND purpose = 'image_generation' AND catalog_model = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind("tokenhub/seedream-image-v5.5")
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(reservation, ("released".to_owned(), 0));
    assert_eq!(assets, 0);
    assert_eq!(usages, 0);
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
    assert_eq!(view.get("assetId"), Some(&Value::Null));
    assert_eq!(view.get("chargedCredits"), Some(&json!(0)));
    assert_eq!(
        view.pointer("/error/code"),
        Some(&json!("unsupported_media_type"))
    );
    Ok(())
}

#[tokio::test]
async fn generate_image_reference_handles_resolve_and_dispatch_server_renditions() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    fx.enable_model("tokenhub/seedream-image-v5.0-flash", false)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let reference_asset = seed_chat_reference_asset(&fx, chat, "asset:a1").await?;

    // Catalog entries without reference support or with user-reference data policy off reject.
    let flash_args = json!({
        "purpose": "edit",
        "prompt": "Match this style",
        "aspectRatio": "16:9",
        "model": "tokenhub/seedream-image-v5.0-flash",
        "referenceHandles": ["asset:a1"],
        "settings": {"size": "1K", "background": "opaque", "seed": null},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "ref-flash",
        "generate_image",
        &flash_args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Reference not allowed."))?;
    let _ = fx
        .chat_turn(
            &fx.owner.token,
            chat,
            "Try a reference on a no-reference model",
        )
        .await?;
    let last = fx.llm.chat_requests().last().cloned().unwrap_or_default();
    assert!(
        last.contains("unsupported_setting") && last.contains("referenceHandles"),
        "{last}"
    );

    // A handle not bound in this chat is rejected without leaking another asset or id.
    let missing_args = json!({
        "purpose": "edit",
        "prompt": "Match this style",
        "aspectRatio": "16:9",
        "model": "tokenhub/seedream-image-v5.5",
        "referenceHandles": ["asset:a99"],
        "settings": {"size": "2K", "background": "opaque", "seed": null},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "ref-missing",
        "generate_image",
        &missing_args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Reference unavailable."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Use a missing reference")
        .await?;
    let last = fx.llm.chat_requests().last().cloned().unwrap_or_default();
    assert!(last.contains("reference_unavailable"), "{last}");
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let proposals: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM image_generation_proposals WHERE tenant_id = $1 AND chat_id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(chat)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(proposals, 0, "denied references never create proposals");

    // A resolvable handle creates a proposal and dispatches only the server rendition bytes.
    let valid_args = json!({
        "purpose": "edit",
        "prompt": "Repaint this reference in watercolor",
        "aspectRatio": "16:9",
        "model": "tokenhub/seedream-image-v5.5",
        "referenceHandles": ["asset:a1"],
        "settings": {"size": "2K", "background": "opaque", "seed": null},
    });
    fx.llm.enqueue_chat(sse_tool_calls(&[(
        "ref-valid",
        "generate_image",
        &valid_args.to_string(),
    )]))?;
    fx.llm.enqueue_chat(sse_text("Proposed."))?;
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Use the attached reference")
        .await?;
    let (proposal_id, quote_id) = create_proposal_via_db(&fx, chat).await?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let handles_json: Value = sqlx::query_scalar(
        "SELECT reference_handles_json FROM image_generation_proposals \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(handles_json, json!(["asset:a1"]));

    let (status, created) =
        approve(&fx, chat, proposal_id, quote_id, "ref-valid-key", json!({})).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let job_id: Uuid = serde_json::from_value(created.get("id").cloned().ok_or("job id")?)?;
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let reference_digests: Value = sqlx::query_scalar(
        "SELECT reference_digests_json FROM image_generation_jobs \
         WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(job_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(
        reference_digests.pointer("/0/assetId"),
        Some(&json!(reference_asset))
    );
    assert_eq!(
        reference_digests.pointer("/0/handle"),
        Some(&json!("asset:a1"))
    );

    let transport = seedream_provider_transport(tiny_png());
    let image_provider = provider(Arc::clone(&transport));
    let staged =
        process_next_job_for_tenant(&fx.pool, &fx.store, fx.tenant, image_provider.as_ref())
            .await?
            .ok_or("staged outcome")?;
    assert_eq!(staged, ImageJobRunOutcome::Finalizing);
    let request = transport
        .captured()
        .into_iter()
        .next()
        .ok_or("provider request")?;
    let body: Value = serde_json::from_slice(request.body.as_deref().unwrap_or_default())?;
    let refs = body
        .get("reference_images")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(refs.len(), 1, "one server-produced reference rendition");
    assert!(
        refs.first()
            .and_then(Value::as_str)
            .is_some_and(|uri| uri.starts_with("data:image/png;base64,")),
        "{body}"
    );
    let settled = settle_generation(&fx, image_provider.as_ref())
        .await?
        .ok_or("settled outcome")?;
    assert!(
        matches!(
            settled,
            ImageJobRunOutcome::Succeeded {
                charged_credits: 30,
                ..
            }
        ),
        "{settled:?}"
    );
    Ok(())
}
