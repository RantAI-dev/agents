//! Decline, workspace image-generation settings, nullable cap clearing and decision races.
use crate::image_generation_support::*;

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::sync::Barrier;
use uuid::Uuid;

#[tokio::test]
async fn decline_requires_owner_idempotency_and_invalidates_quote() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;
    let credits_before = fx.available_credits(fx.tenant).await?;
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;

    // Missing Idempotency-Key and unknown reasons are rejected before any state change.
    let (status, missing) = fx
        .call_json(
            Method::POST,
            &format!("/v1/image-generation-proposals/{proposal_id}/decline"),
            Some(&fx.owner.token),
            Some(json!({"reason": "use_existing"})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    assert_eq!(error_code(&missing), "idempotency_key_required");
    let (status, bad_reason) = fx
        .decline_proposal(
            &fx.owner.token,
            proposal_id,
            "generate_anyway",
            &format!("bad-reason-{}", Uuid::now_v7()),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_reason}");

    // Same-tenant other user and cross-tenant outsider both see 404.
    for (token, label) in [
        (&fx.member.token, "member"),
        (&fx.outsider.token, "outsider"),
    ] {
        let (status, denied) = fx
            .decline_proposal(
                token,
                proposal_id,
                "use_existing",
                &format!("{label}-{}", Uuid::now_v7()),
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{label}: {denied}");
    }

    let first_key = format!("decline-{}", Uuid::now_v7());
    let (status, declined) = fx
        .decline_proposal(&fx.owner.token, proposal_id, "use_existing", &first_key)
        .await?;
    assert_eq!(status, StatusCode::OK, "{declined}");
    assert_eq!(declined.get("proposalId"), Some(&json!(proposal_id)));
    assert_eq!(declined.get("status"), Some(&json!("declined")));
    assert_eq!(declined.get("quoteId"), Some(&json!(quote_id)));

    // Repeat with the same key and with a fresh key returns the same declined state.
    let (status, replay) = fx
        .decline_proposal(&fx.owner.token, proposal_id, "use_existing", &first_key)
        .await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, declined);
    let (status, repeat) = fx
        .decline_proposal(
            &fx.owner.token,
            proposal_id,
            "skip",
            &format!("repeat-{}", Uuid::now_v7()),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{repeat}");
    assert_eq!(repeat, declined, "repeat keeps the same declined state");

    // The stored proposal card reloads as declined.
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
    let card = chat_view
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|message| message.pointer("/imageProposal/proposalId") == Some(&json!(proposal_id)))
        .ok_or("proposal card missing from reloaded chat")?;
    assert_eq!(
        card.pointer("/imageProposal/status"),
        Some(&json!("declined")),
        "{card}"
    );

    // The live quote was invalidated; approving it now reports proposal_declined.
    let (status, late) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        &format!("late-{}", Uuid::now_v7()),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{late}");
    assert_eq!(
        late.pointer("/error/details/reason"),
        Some(&json!("proposal_declined"))
    );
    assert_eq!(fx.job_count(fx.tenant).await?, 0);
    assert_eq!(fx.available_credits(fx.tenant).await?, credits_before);

    // The next turn's context carries the decline as the tool outcome.
    let _ = fx
        .chat_turn(&fx.owner.token, chat, "Anything else?")
        .await?;
    let last = fx.llm.chat_requests().last().cloned().unwrap_or_default();
    assert!(last.contains("declined_image_proposals"), "{last}");
    assert!(last.contains(&proposal_id.to_string()), "{last}");
    assert!(last.contains("use_existing"), "{last}");

    // Even inside the owner's live chat, a proposal bound to another actor is not declinable.
    let (mismatch_proposal, _) = propose_with_tool(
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
            "UPDATE image_generation_proposals SET actor_user_id = $3 \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(fx.tenant.as_uuid())
        .bind(mismatch_proposal)
        .bind(fx.member.user_id.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, wrong_actor) = fx
        .decline_proposal(
            &fx.owner.token,
            mismatch_proposal,
            "skip",
            &format!("wrong-actor-{}", Uuid::now_v7()),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{wrong_actor}");

    // Declining an approved proposal conflicts.
    let (approved_proposal, approved_quote) = propose_with_tool(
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
        approved_proposal,
        approved_quote,
        &format!("approve-{}", Uuid::now_v7()),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    let (status, conflict) = fx
        .decline_proposal(
            &fx.owner.token,
            approved_proposal,
            "skip",
            &format!("decline-approved-{}", Uuid::now_v7()),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(error_code(&conflict), "conflict");
    Ok(())
}

#[tokio::test]
async fn workspace_settings_admin_gate_validation_and_nullable_caps() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    // Non-admin is forbidden on both routes; admin control succeeds on the same resource.
    let (status, denied) = fx
        .call_json(
            Method::GET,
            "/v1/admin/image-generation/settings",
            Some(&fx.member.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(error_code(&denied), "permission_denied");
    let (status, denied_put) = fx
        .put_image_settings(&fx.member.token, json!({"perJobCreditCap": 50}))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied_put}");
    let (status, initial) = fx
        .call_json(
            Method::GET,
            "/v1/admin/image-generation/settings",
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert_eq!(initial.get("perJobCreditCap"), Some(&Value::Null));
    assert_eq!(initial.get("monthlyCreditCap"), Some(&Value::Null));
    assert_eq!(initial.get("defaultSettings"), Some(&json!({})));
    assert_eq!(initial.get("fallbackOrder"), Some(&json!([])));

    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    fx.enable_model("tokenhub/hy-image-v3.5", false).await?;

    // Unknown, disabled, and duplicate fallback keys are rejected with 400.
    for bad in [
        json!({"fallbackOrder": ["tokenhub/not-a-model"]}),
        json!({"fallbackOrder": ["tokenhub/kling-image-v4"]}),
        json!({"fallbackOrder": [
            "tokenhub/seedream-image-v5.5",
            "tokenhub/seedream-image-v5.5"
        ]}),
    ] {
        let (status, rejected) = fx.put_image_settings(&fx.owner.token, bad.clone()).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {rejected}");
    }

    let (status, updated) = fx
        .put_image_settings(
            &fx.owner.token,
            json!({
                "perJobCreditCap": 100,
                "monthlyCreditCap": 500,
                "defaultSettings": {"size": "2K", "background": "opaque"},
                "fallbackOrder": [
                    "tokenhub/hy-image-v3.5",
                    "tokenhub/seedream-image-v5.5"
                ]
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated.get("perJobCreditCap"), Some(&json!(100)));
    assert_eq!(updated.get("monthlyCreditCap"), Some(&json!(500)));
    assert_eq!(updated.pointer("/defaultSettings/size"), Some(&json!("2K")));
    assert_eq!(
        updated.get("fallbackOrder"),
        Some(&json!([
            "tokenhub/hy-image-v3.5",
            "tokenhub/seedream-image-v5.5"
        ]))
    );

    // Omitting a field keeps it; explicit null clears a cap.
    let (status, partial) = fx
        .put_image_settings(&fx.owner.token, json!({"monthlyCreditCap": 900}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{partial}");
    assert_eq!(partial.get("perJobCreditCap"), Some(&json!(100)));
    assert_eq!(partial.get("monthlyCreditCap"), Some(&json!(900)));
    assert_eq!(partial.pointer("/defaultSettings/size"), Some(&json!("2K")));
    assert_eq!(
        partial.get("fallbackOrder"),
        Some(&json!([
            "tokenhub/hy-image-v3.5",
            "tokenhub/seedream-image-v5.5"
        ]))
    );
    let (status, cleared) = fx
        .put_image_settings(&fx.owner.token, json!({"perJobCreditCap": null}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared.get("perJobCreditCap"), Some(&Value::Null));
    assert_eq!(cleared.get("monthlyCreditCap"), Some(&json!(900)));
    assert_eq!(cleared.pointer("/defaultSettings/size"), Some(&json!("2K")));
    assert_eq!(
        cleared.get("fallbackOrder"),
        Some(&json!([
            "tokenhub/hy-image-v3.5",
            "tokenhub/seedream-image-v5.5"
        ]))
    );
    let (status, reloaded) = fx
        .call_json(
            Method::GET,
            "/v1/admin/image-generation/settings",
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{reloaded}");
    assert_eq!(reloaded, cleared);

    // The fallback order is reflected in the admin catalog shape without moving caps.
    let (status, catalog) = fx
        .call_json(
            Method::GET,
            "/v1/admin/image-models",
            Some(&fx.owner.token),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert_eq!(catalog.get("perJobCreditCap"), Some(&Value::Null));
    assert_eq!(catalog.get("monthlyCreditCap"), Some(&json!(900)));
    let data = catalog
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let hy = data
        .iter()
        .find(|entry| entry.get("key") == Some(&json!("tokenhub/hy-image-v3.5")))
        .ok_or("hy entry")?;
    let seedream = data
        .iter()
        .find(|entry| entry.get("key") == Some(&json!("tokenhub/seedream-image-v5.5")))
        .ok_or("seedream entry")?;
    assert_eq!(hy.get("fallbackOrder"), Some(&json!(1)));
    assert_eq!(seedream.get("fallbackOrder"), Some(&json!(2)));

    // Model PUT now only accepts enabled/isDefault.
    let (status, rejected) = fx
        .call_json(
            Method::PUT,
            "/v1/admin/image-models/tokenhub/seedream-image-v5.5",
            Some(&fx.owner.token),
            Some(json!({"perJobCreditCap": 1})),
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    Ok(())
}

#[tokio::test]
async fn cleared_caps_do_not_block_admission() -> TestResult {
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
    let credits_before = fx.available_credits(fx.tenant).await?;

    let (status, caps) = fx
        .put_image_settings(
            &fx.owner.token,
            json!({"perJobCreditCap": 10, "monthlyCreditCap": 10}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{caps}");
    let (status, denied) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        &format!("capped-{}", Uuid::now_v7()),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(error_code(&denied), "insufficient_credits");
    assert_eq!(fx.job_count(fx.tenant).await?, 0);

    // Clearing only the per-job cap still leaves the monthly cap enforcing admission.
    let (status, per_job_cleared) = fx
        .put_image_settings(&fx.owner.token, json!({"perJobCreditCap": null}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{per_job_cleared}");
    let (status, monthly_denied) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        &format!("monthly-capped-{}", Uuid::now_v7()),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{monthly_denied}");

    // Clearing the monthly cap too means no cap at admission.
    let (status, cleared) = fx
        .put_image_settings(&fx.owner.token, json!({"monthlyCreditCap": null}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared.get("perJobCreditCap"), Some(&Value::Null));
    assert_eq!(cleared.get("monthlyCreditCap"), Some(&Value::Null));
    let (status, created) = approve(
        &fx,
        chat,
        proposal_id,
        quote_id,
        &format!("uncapped-{}", Uuid::now_v7()),
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{created}");
    assert_eq!(created.get("reservedCredits"), Some(&json!(30)));
    assert_eq!(fx.job_count(fx.tenant).await?, 1);
    assert_eq!(fx.available_credits(fx.tenant).await?, credits_before - 30);
    Ok(())
}

#[tokio::test]
async fn concurrent_declines_and_decline_approval_race_have_one_winner() -> TestResult {
    let Some(fx) = Fixture::new(true).await? else {
        return Ok(());
    };
    fx.enable_model("tokenhub/seedream-image-v5.5", true)
        .await?;
    let chat = fx.create_chat(&fx.owner.token).await?;

    // Two concurrent decline calls converge on the same declined state without a job.
    let (proposal_id, _) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let barrier = Arc::new(Barrier::new(2));
    let mut futures: Vec<TestFut<'_, TestResult<(StatusCode, Value)>>> = Vec::new();
    for _ in 0..2 {
        let barrier = Arc::clone(&barrier);
        let fx_ref = &fx;
        let key = format!("decline-race-{}", Uuid::now_v7());
        futures.push(Box::pin(async move {
            barrier.wait().await;
            fx_ref
                .decline_proposal(&fx_ref.owner.token, proposal_id, "use_existing", &key)
                .await
        }));
    }
    let results = join_all(futures).await;
    let mut states = Vec::new();
    for result in results {
        let (status, value) = result?;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value.get("status"), Some(&json!("declined")));
        states.push(value);
    }
    assert_eq!(states.first(), states.get(1));
    assert_eq!(fx.job_count(fx.tenant).await?, 0);

    // Decline racing approval: serialization on the proposal leaves exactly one winner.
    let (proposal_id, quote_id) = propose_with_tool(
        &fx,
        chat,
        "tokenhub/seedream-image-v5.5",
        "16:9",
        json!({"size": "2K"}),
    )
    .await?;
    let barrier = Arc::new(Barrier::new(2));
    let decline_barrier = Arc::clone(&barrier);
    let fx_decline = &fx;
    let decline_key = format!("race-decline-{}", Uuid::now_v7());
    let decline_future: TestFut<'_, TestResult<(StatusCode, Value)>> = Box::pin(async move {
        decline_barrier.wait().await;
        fx_decline
            .decline_proposal(
                &fx_decline.owner.token,
                proposal_id,
                "use_existing",
                &decline_key,
            )
            .await
    });
    let approve_barrier = Arc::clone(&barrier);
    let fx_approve = &fx;
    let approve_key = format!("race-approve-{}", Uuid::now_v7());
    let approve_future: TestFut<'_, TestResult<(StatusCode, Value)>> = Box::pin(async move {
        approve_barrier.wait().await;
        approve(
            fx_approve,
            chat,
            proposal_id,
            quote_id,
            &approve_key,
            json!({}),
        )
        .await
    });
    let mut results = join_all(vec![decline_future, approve_future])
        .await
        .into_iter();
    let (decline_status, decline_body) = results.next().ok_or("missing decline result")??;
    let (approve_status, approve_body) = results.next().ok_or("missing approve result")??;
    let decline_won = decline_status == StatusCode::OK;
    let approve_won = approve_status == StatusCode::ACCEPTED;
    assert!(
        decline_won ^ approve_won,
        "exactly one winner: decline={decline_status} {decline_body}, approve={approve_status} {approve_body}"
    );
    if decline_won {
        assert_eq!(decline_body.get("status"), Some(&json!("declined")));
        assert_eq!(approve_status, StatusCode::CONFLICT, "{approve_body}");
        assert_eq!(
            approve_body.pointer("/error/details/reason"),
            Some(&json!("proposal_declined"))
        );
        assert_eq!(fx.job_count(fx.tenant).await?, 0);
    } else {
        assert_eq!(approve_body.get("status"), Some(&json!("queued")));
        assert_eq!(decline_status, StatusCode::CONFLICT, "{decline_body}");
        assert_eq!(fx.job_count(fx.tenant).await?, 1);
    }
    let mut tx = fx
        .pool
        .begin_tenant(fx.tenant, Some(fx.owner.user_id))
        .await?;
    let state: String = sqlx::query_scalar(
        "SELECT state FROM image_generation_proposals WHERE tenant_id = $1 AND id = $2",
    )
    .bind(fx.tenant.as_uuid())
    .bind(proposal_id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(state, if decline_won { "declined" } else { "approved" });
    Ok(())
}
