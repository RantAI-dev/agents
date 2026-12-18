use super::*;

const BRIEF: &str = "Create a motion video to sell my app, with HR and IT agents.";
const PROMISE: &str = "Here's a storyboard for the sales film — confirm or edit it, then **Create draft** builds the video.";

async fn boards(fx: &Fx, chat: Uuid) -> TestResult<Vec<Value>> {
    let (status, response) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{chat}/motion/storyboards"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{response}");
    Ok(serde_json::from_value(
        response.get("data").cloned().ok_or("no boards")?,
    )?)
}

#[tokio::test]
async fn promised_storyboard_is_completed_in_the_same_turn_once() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.create_chat("Motion brief").await?;
    fx.stub.enqueue(PROMISE)?;
    fx.stub
        .enqueue(&storyboard_artifact("Find the right agent."))?;
    let (status, stream) = fx
        .post_chat_message_text(chat, json!({"content": BRIEF}))
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(stream.contains("event: done"), "{stream}");
    let saved = boards(&fx, chat).await?;
    assert_eq!(saved.len(), 1, "a promise is not a storyboard: {stream}");
    let board = saved.first().ok_or("missing board")?;
    assert_eq!(board.get("state"), Some(&json!("draft")));
    assert_eq!(
        board.pointer("/shots/0/copy"),
        Some(&json!("Find the right agent."))
    );
    assert!(stream.contains("Find the right agent."));
    let (_, history) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{chat}"),
            Some(&fx.tok_owner),
            None,
            None,
        )
        .await?;
    let assistant = history
        .pointer("/messages/1")
        .ok_or("missing assistant message")?;
    assert_eq!(
        assistant.get("id").ok_or("missing message id")?,
        board.get("messageId").ok_or("missing board message id")?
    );
    assert!(
        assistant
            .get("content")
            .and_then(Value::as_str)
            .is_some_and(|v| v.starts_with(PROMISE) && v.contains("Find the right agent."))
    );
    assert_eq!(motion_prism_count(&fx).await?, 0);
    assert_eq!(fx.stub.bodies().len(), 2);
    let request: Value = serde_json::from_str(&fx.stub.body(1))?;
    assert!(request.get("tools").is_none());
    assert!(
        request
            .get("messages")
            .ok_or("missing messages")?
            .to_string()
            .contains(BRIEF)
    );
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let (input, output, revs): (i64, i64, String) = sqlx::query_as(
        "SELECT u.input_tokens, u.output_tokens, r.prompt_revs FROM usage_events u
         JOIN chat_runs r ON r.id = u.run_id WHERE r.session_id = $1 AND u.purpose = 'chat'",
    )
    .bind(chat)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!((input, output), (20, 10));
    assert!(revs.contains("prism_motion_storyboard_complete@1"));
    Ok(())
}

#[tokio::test]
async fn missing_board_recovery_cannot_create_a_prism_or_loop() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.create_chat("Motion brief").await?;
    fx.stub.enqueue(PROMISE)?;
    fx.stub.enqueue(&format!(
        "<rantai-artifact id=\"film\" kind=\"motion\" title=\"Film\">{}</rantai-artifact>",
        scene_multi()
    ))?;
    let (_, stream) = fx
        .post_chat_message_text(chat, json!({"content": BRIEF}))
        .await?;
    assert_eq!(fx.stub.bodies().len(), 2);
    assert!(!stream.contains("Bright by nature."));
    assert!(stream.contains("event: failed"), "{stream}");
    assert!(boards(&fx, chat).await?.is_empty());
    assert_eq!(motion_prism_count(&fx).await?, 0);
    Ok(())
}

#[tokio::test]
async fn no_extra_completion_for_clarification_advice_or_an_existing_board() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    for (question, reply, count) in [
        (
            BRIEF,
            "Should the storyboard be for a phone or a desktop?",
            0,
        ),
        (
            "How do I make a motion video?",
            "Review your storyboard and choose Create draft.",
            0,
        ),
        ("How do I make a motion video?", PROMISE, 0),
        ("Don't create a video yet.", PROMISE, 0),
        (BRIEF, "Here's how to use the storyboard editor.", 0),
        (
            BRIEF,
            &format!("{PROMISE}\n\n{}", storyboard_artifact("Find your team.")),
            1,
        ),
    ] {
        let before = fx.stub.bodies().len();
        let chat = fx.create_chat("Video question").await?;
        fx.stub.enqueue(reply)?;
        let (_, stream) = fx
            .post_chat_message_text(chat, json!({"content": question}))
            .await?;
        assert!(stream.contains("event: done"), "{stream}");
        assert_eq!(fx.stub.bodies().len(), before + 1);
        assert_eq!(boards(&fx, chat).await?.len(), count);
    }
    Ok(())
}

#[tokio::test]
async fn invalid_scene_gets_one_corrected_build_with_the_confirmed_timing() -> TestResult {
    const NAME: &str = "invalid_scene_gets_one_corrected_build_with_the_confirmed_timing";
    if !enter_render_child(NAME).await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (chat, board) = create_storyboard(&fx, "Bright by nature.").await?;
    let id: Uuid = serde_json::from_value(board.get("id").cloned().ok_or("missing board id")?)?;
    let mut broken = scene_multi();
    *broken
        .pointer_mut("/scenes/1/startFrame")
        .ok_or("missing second scene")? = json!(0);
    fx.stub.enqueue(&broken.to_string())?;
    fx.stub.enqueue(&scene_multi().to_string())?;
    let (status, _) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/motion/storyboards/{id}/draft"),
            Some(&fx.tok_owner),
            Some(json!({"expectedRevision":1})),
            Some(&Uuid::now_v7().to_string()),
        )
        .await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    let ready = wait_storyboard(&fx, chat, id).await?;
    assert_eq!(ready.get("state"), Some(&json!("ready")), "{ready}");
    assert_eq!(motion_prism_count(&fx).await?, 1);
    assert_eq!(fx.stub.bodies().len(), 3);
    assert!(fx.stub.user_content(1).contains("\"startFrame\":90"));
    let repair = fx.stub.user_content(2);
    assert!(
        repair.contains("scenes_not_contiguous at /scenes/1/startFrame"),
        "{repair}"
    );
    Ok(())
}

#[tokio::test]
async fn malformed_scene_exhausts_one_correction_without_saving_a_version() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let id = seed_storyboard_with_shot_asset(&fx, None, None).await?;
    fx.stub.enqueue("Here is the draft.")?;
    fx.stub.enqueue("{malformed}")?;
    let report = agents_worker::motion::sweep_motion_storyboards_tenant(
        &fx.pool,
        &fx.stub.llm_config(),
        fx.tenant_a,
        1,
    )
    .await?;
    assert_eq!(report.failed, 1);
    assert_eq!(fx.stub.bodies().len(), 2);
    assert!(
        fx.stub
            .user_content(1)
            .contains("did not return a JSON object")
    );
    assert_eq!(motion_prism_count(&fx).await?, 0);
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let (state, code, diagnostics): (String, String, Value) = sqlx::query_as(
        "SELECT state, error_code, diagnostics_json FROM prism_motion_storyboards WHERE id=$1",
    )
    .bind(id)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(state, "failed");
    assert_eq!(code, "motion_invalid");
    assert!(
        diagnostics
            .to_string()
            .contains("did not return valid JSON")
    );
    Ok(())
}

#[tokio::test]
async fn reasoning_only_token_limit_is_accounted_and_never_saved_as_a_scene() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let id = seed_storyboard_with_shot_asset(&fx, None, None).await?;
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("UPDATE prism_motion_storyboards SET model = 'hy4-flash' WHERE id = $1")
        .bind(id)
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    let stop = json!({"choices":[{"delta":{}, "finish_reason":"length"}]});
    let usage = json!({"choices":[],"usage":{"prompt_tokens":848,"completion_tokens":8192,
        "completion_tokens_details":{"reasoning_tokens":8192}}});
    fx.stub.enqueue_stream(
        format!("data: {stop}\n\ndata: {usage}\n\ndata: [DONE]\n\n"),
        0,
    )?;
    let mut config = fx.stub.llm_config();
    // A loopback proxy with the upstream name in its path exercises the TokenHub wire options.
    config.base_url = Some(Arc::from(format!(
        "{}/tokenhub-intl.tencentcloudmaas.com/v1",
        fx.stub.base_url()
    )));
    let report =
        agents_worker::motion::sweep_motion_storyboards_tenant(&fx.pool, &config, fx.tenant_a, 1)
            .await?;
    assert_eq!(report.failed, 1);
    assert_eq!(fx.stub.bodies().len(), 1);
    let request: Value = serde_json::from_str(&fx.stub.body(0))?;
    assert_eq!(request.pointer("/thinking/type"), Some(&json!("disabled")));
    assert_eq!(request.get("max_tokens"), Some(&json!(8192)));
    assert_eq!(motion_prism_count(&fx).await?, 0);
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let (code, diagnostics): (String, Value) = sqlx::query_as(
        "SELECT error_code, diagnostics_json FROM prism_motion_storyboards WHERE id=$1",
    )
    .bind(id)
    .fetch_one(tx.conn())
    .await?;
    let tokens: (i64, i64) = sqlx::query_as(
        "SELECT output_tokens, reasoning_tokens FROM usage_events
         WHERE purpose='prism_motion_storyboard' AND user_id=$1",
    )
    .bind(fx.owner.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(tokens, (8192, 8192));
    assert_eq!(code, "motion_invalid");
    assert!(diagnostics.to_string().contains("output limit"));
    Ok(())
}

#[tokio::test]
async fn storyboard_correction_rechecks_assets_before_another_model_request() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let file_id = Uuid::now_v7();
    fx.seed_attachment_bytes(file_id, "image.png", "image/png", b"source")
        .await?;
    let id = seed_storyboard_with_shot_asset(&fx, Some(file_id), None).await?;
    // Keep the first response in flight long enough to commit the revocation on a second connection.
    fx.stub.enqueue_delayed("{}", 700)?;
    fx.stub.enqueue(&scene_multi().to_string())?;
    let pool = fx.pool.clone();
    let config = fx.stub.llm_config();
    let tenant = fx.tenant_a;
    let sweep = tokio::spawn(async move {
        agents_worker::motion::sweep_motion_storyboards_tenant(&pool, &config, tenant, 1).await
    });
    fx.stub.wait_captured(1).await?;
    let mut tx = fx.pool.begin_tenant(tenant, Some(fx.owner)).await?;
    let changed = sqlx::query("UPDATE chat_attachments SET expires_at = now() - INTERVAL '1 hour' WHERE tenant_id=$1 AND id=$2")
        .bind(tenant.as_uuid()).bind(file_id).execute(tx.conn()).await?;
    assert_eq!(changed.rows_affected(), 1);
    tx.commit().await?;
    assert_eq!(sweep.await??.failed, 1);
    assert_eq!(
        fx.stub.bodies().len(),
        1,
        "file metadata sent after revocation"
    );
    assert_eq!(motion_prism_count(&fx).await?, 0);
    let mut tx = fx.pool.begin_tenant(tenant, Some(fx.owner)).await?;
    let code: String =
        sqlx::query_scalar("SELECT error_code FROM prism_motion_storyboards WHERE id=$1")
            .bind(id)
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    assert_eq!(code, "not_found");
    Ok(())
}

#[tokio::test]
async fn unusable_followup_does_not_claim_a_storyboard_was_created() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let mut invalid_timing = storyboard_json("Missing timing");
    *invalid_timing
        .pointer_mut("/shots/0/durationFrames")
        .ok_or("missing duration")? = json!(0);
    let mut inaccessible = storyboard_json("Missing asset");
    *inaccessible
        .pointer_mut("/shots/0/assetRefs")
        .ok_or("missing asset refs")? = json!([Uuid::now_v7()]);
    for bad_board in [invalid_timing, inaccessible] {
        let before = fx.stub.bodies().len();
        let chat = fx.create_chat("Motion brief").await?;
        fx.stub
            .enqueue("Berikut storyboard untuk film produk Anda.")?;
        fx.stub.enqueue(&format!(
            r#"<rantai-artifact id="sales" kind="motion" title="Film">{bad_board}</rantai-artifact>"#
        ))?;
        let (_, stream) = fx
            .post_chat_message_text(chat, json!({"content":"Tolong buatkan video promosi."}))
            .await?;
        assert_eq!(fx.stub.bodies().len(), before + 2);
        assert!(stream.contains("event: failed"), "{stream}");
        assert!(!stream.contains("rantai-artifact"), "{stream}");
        assert!(boards(&fx, chat).await?.is_empty());
    }
    assert_eq!(motion_prism_count(&fx).await?, 0);
    Ok(())
}
