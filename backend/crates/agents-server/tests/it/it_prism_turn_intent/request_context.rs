//! Stored turn context, focus, versioned attachments and retry.
use super::*;

fn user_rows(messages: &[Value]) -> Vec<&Value> {
    messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .collect()
}

#[tokio::test]
async fn a_reused_slug_for_a_prism_this_turn_never_saw_creates_a_new_prism() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::tag("chart", "<h1>OLDCHART</h1>"))?;
    fx.turn(
        chat,
        json!({ "content": "make it", "prismIntent": { "create": { "kind": "html" } } }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let old_id: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("old prism")?,
    )?;

    // A create-intent turn shows no bound Prism, so reusing the common slug is a new Prism.
    fx.stub.enqueue(&Fx::tag("chart", "<h1>NEWCHART</h1>"))?;
    fx.turn(
        chat,
        json!({ "content": "make a chart", "prismIntent": { "create": { "kind": "html" } } }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let occurrences = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(occurrences.len(), 2, "{reg}");
    let new_id: Uuid = serde_json::from_value(
        occurrences
            .get(1)
            .and_then(|o| o.get("prismId"))
            .cloned()
            .ok_or("new prism")?,
    )?;
    assert_ne!(old_id, new_id);
    assert_eq!(fx.versions(old_id).await?.len(), 1, "old Prism untouched");
    assert_eq!(fx.versions(new_id).await?.len(), 1);

    // Paired control: a follow-up about the bound Prism still versions it.
    let control = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::svg_tag("chart", "V1CHART"))?;
    fx.turn(
        control,
        json!({ "content": "make it", "prismIntent": { "create": { "kind": "svg" } } }),
    )
    .await?;
    let control_reg = fx.registry(control).await?;
    let control_id: Uuid = serde_json::from_value(
        control_reg
            .pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("control prism")?,
    )?;
    fx.stub.enqueue(&Fx::svg_tag("chart", "V2CHART"))?;
    fx.turn(control, json!({ "content": "change the heading" }))
        .await?;
    let control_versions = fx.versions(control_id).await?;
    assert_eq!(control_versions.len(), 2, "{control_versions:?}");
    assert_eq!(
        control_versions.first().map(|(_, body)| body.as_str()),
        Some("<svg><text>V2CHART</text></svg>")
    );
    Ok(())
}

#[tokio::test]
async fn focus_prism_beats_a_more_recently_touched_prism() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let two = format!(
        "{}\n{}",
        Fx::svg_tag("doc", "DOCBODYTOKEN"),
        "<rantai-artifact id=\"notes\" kind=\"svg\" title=\"Notes\">\
         <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 80 30\">\
         <text x=\"4\" y=\"18\">NOTESBODYTOKEN</text></svg></rantai-artifact>"
    );
    fx.stub.enqueue(&two)?;
    fx.turn(chat, json!({ "content": "make two things" }))
        .await?;
    let reg = fx.registry(chat).await?;
    let doc_prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("doc prism")?,
    )?;
    let notes_prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/1/prismId")
            .cloned()
            .ok_or("notes prism")?,
    )?;
    fx.studio_version(
        notes_prism,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 80 30\">\
         <text x=\"4\" y=\"18\">NOTESNEWTOKEN</text></svg>",
        1,
    )
    .await?;

    // Paired control: without focus, the most recently touched Prism is shown.
    fx.stub.enqueue("plain follow-up")?;
    fx.turn(chat, json!({ "content": "ubah judulnya saja" }))
        .await?;
    let system = fx.stub.system_prompt(1);
    assert!(system.contains("NOTESNEWTOKEN"), "old rule: {system}");
    assert!(!system.contains("DOCBODYTOKEN"), "old rule: {system}");

    fx.stub.enqueue("focused follow-up")?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "ubah judulnya saja",
                "focusPrism": { "prismId": doc_prism }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");
    let system = fx.stub.system_prompt(2);
    assert!(system.contains("DOCBODYTOKEN"), "focused source: {system}");
    assert!(
        !system.contains("NOTESNEWTOKEN"),
        "the more recently touched source stays out: {system}"
    );
    assert!(system.contains(&doc_prism.to_string()), "{system}");

    let messages = fx.chat_messages(chat).await?;
    let last_user = user_rows(&messages)
        .into_iter()
        .last()
        .cloned()
        .ok_or("last user")?;
    assert_eq!(
        last_user
            .pointer("/requestContext/focusPrism/prismId")
            .and_then(Value::as_str),
        Some(doc_prism.to_string().as_str())
    );
    Ok(())
}

#[tokio::test]
async fn prism_refs_with_a_version_sends_that_versions_source() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.make_prism("Doc", "<h1>V1TOKEN</h1>").await?;
    fx.studio_version(prism, "<h1>V2TOKEN</h1>", 1).await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;

    fx.stub.enqueue("first")?;
    fx.turn(
        chat,
        json!({
            "content": "look at this",
            "prismRefs": [{ "prismId": prism, "version": 1 }]
        }),
    )
    .await?;
    let system = fx.stub.system_prompt(0);
    assert!(system.contains("V1TOKEN"), "named version: {system}");
    assert!(!system.contains("V2TOKEN"), "head stays out: {system}");
    assert!(system.contains("version: 1"), "{system}");

    // Paired control: without a version, the shown version is sent.
    fx.stub.enqueue("second")?;
    fx.turn(
        chat,
        json!({ "content": "look again", "prismRefs": [{ "prismId": prism }] }),
    )
    .await?;
    let system = fx.stub.system_prompt(1);
    assert!(system.contains("V2TOKEN"), "shown version: {system}");
    assert!(!system.contains("V1TOKEN"), "{system}");

    let messages = fx.chat_messages(chat).await?;
    let users = user_rows(&messages);
    assert_eq!(
        users
            .first()
            .and_then(|m| m.pointer("/requestContext/prismRefs/0/version"))
            .and_then(Value::as_i64),
        Some(1)
    );
    assert_eq!(
        users
            .get(1)
            .and_then(|m| m.pointer("/requestContext/prismRefs/0/version"))
            .and_then(Value::as_i64),
        Some(2)
    );
    Ok(())
}

#[tokio::test]
async fn retry_of_a_message_uses_its_stored_request_context() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let a = fx.make_prism("A", "<h1>ATOKEN</h1>").await?;
    let b = fx.make_prism("B", "<h1>BTOKEN</h1>").await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue("answer a")?;
    fx.turn(
        chat,
        json!({
            "content": "same instruction",
            "prismRefs": [{ "prismId": a, "version": 1 }]
        }),
    )
    .await?;
    fx.stub.enqueue("answer b")?;
    fx.turn(
        chat,
        json!({
            "content": "same instruction",
            "prismRefs": [{ "prismId": b, "version": 1 }]
        }),
    )
    .await?;
    assert!(fx.stub.system_prompt(0).contains("ATOKEN"));
    assert!(fx.stub.system_prompt(1).contains("BTOKEN"));

    // After reload the stored request context still names each Prism.
    let messages = fx.chat_messages(chat).await?;
    let users = user_rows(&messages);
    assert_eq!(users.len(), 2);
    let first_id = users
        .first()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .ok_or("first user id")?
        .to_owned();
    assert_eq!(
        users
            .first()
            .and_then(|m| m.pointer("/requestContext/prismRefs/0/prismId"))
            .and_then(Value::as_str),
        Some(a.to_string().as_str())
    );
    assert_eq!(
        users
            .get(1)
            .and_then(|m| m.pointer("/requestContext/prismRefs/0/prismId"))
            .and_then(Value::as_str),
        Some(b.to_string().as_str())
    );

    fx.stub.enqueue("retry answer a")?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "retryOf": first_id,
                "content": "ignored body text",
                "prismRefs": [{ "prismId": b, "version": 1 }],
                "model": "retry-model"
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");
    let system = fx.stub.system_prompt(2);
    assert!(system.contains("ATOKEN"), "stored A: {system}");
    assert!(!system.contains("BTOKEN"), "body B ignored: {system}");
    let body = fx.stub.bodies().get(2).cloned().unwrap_or_default();
    assert!(body.contains("same instruction"), "{body}");
    assert!(!body.contains("ignored body text"), "{body}");
    assert_eq!(fx.stub.model_of(2), "retry-model");

    let messages = fx.chat_messages(chat).await?;
    let users = user_rows(&messages);
    let last = users.last().ok_or("retried user")?;
    assert_eq!(
        last.get("content").and_then(Value::as_str),
        Some("same instruction")
    );
    assert_eq!(
        last.pointer("/requestContext/prismRefs/0/prismId")
            .and_then(Value::as_str),
        Some(a.to_string().as_str())
    );
    Ok(())
}

#[tokio::test]
async fn retry_of_an_edit_checks_the_base_is_still_current() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism = fx.make_prism("Doc", "<h1>BASE</h1>").await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue("plain answer")?;
    fx.turn(
        chat,
        json!({
            "content": "edit it",
            "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
        }),
    )
    .await?;
    let messages = fx.chat_messages(chat).await?;
    let user_id = user_rows(&messages)
        .first()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .ok_or("user id")?
        .to_owned();

    // Paired control: the base is current, so the retry runs with the stored edit intent.
    fx.stub.enqueue("retry answer")?;
    let (status, text) = fx
        .post_message(&fx.tok_owner, chat, json!({ "retryOf": user_id }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");
    let system = fx.stub.system_prompt(1);
    assert!(system.contains("BASE"), "{system}");
    assert!(system.contains(&prism.to_string()), "{system}");

    fx.studio_version(prism, "<h1>MOVED</h1>", 1).await?;
    let calls_before = fx.stub.captured_count();
    let (status, text) = fx
        .post_message(&fx.tok_owner, chat, json!({ "retryOf": user_id }))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    let value: Value = serde_json::from_str(&text)?;
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("prism_edit_not_current")
    );
    assert_eq!(fx.stub.captured_count(), calls_before, "no model call");
    Ok(())
}

#[tokio::test]
async fn retry_of_another_users_or_another_chats_message_is_404() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let other_chat = fx.chat(&fx.tok_other, false).await?;
    fx.stub.enqueue("other answer")?;
    let (status, text) = fx
        .post_message(
            &fx.tok_other,
            other_chat,
            json!({ "content": "other question" }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let (_, other_detail) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{other_chat}"),
            &fx.tok_other,
            None,
        )
        .await?;
    let other_messages = other_detail
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let other_user_id = user_rows(&other_messages)
        .first()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .ok_or("other user id")?
        .to_owned();

    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue("my answer")?;
    fx.turn(chat, json!({ "content": "my question" })).await?;
    let messages = fx.chat_messages(chat).await?;
    let my_user_id = user_rows(&messages)
        .first()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .ok_or("my user id")?
        .to_owned();

    let (status, _) = fx
        .post_message(&fx.tok_owner, chat, json!({ "retryOf": other_user_id }))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "another user's message");
    let another_chat = fx.chat(&fx.tok_owner, false).await?;
    let (status, _) = fx
        .post_message(
            &fx.tok_owner,
            another_chat,
            json!({ "retryOf": my_user_id }),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "another chat's message");

    // Paired control: the owner's own message retries in its own chat.
    fx.stub.enqueue("my retry")?;
    let (status, text) = fx
        .post_message(&fx.tok_owner, chat, json!({ "retryOf": my_user_id }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");
    Ok(())
}

#[tokio::test]
async fn a_manual_fence_save_carries_the_turns_pinned_design_snapshot() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let ds_id = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO design_systems (id, tenant_id, name, tokens_json, design_rules_md) \
             VALUES ($1, $2, 'DS', $3, '- calm')",
        )
        .bind(ds_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(json!({ "color": { "primary": "#b45309", "background": "#ffffff" } }))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue("Here:\n\n```python\nprint('hi')\n```\n")?;
    fx.turn(
        chat,
        json!({ "content": "write code", "designSystemId": ds_id }),
    )
    .await?;
    // The design system changes after the turn pinned its snapshot.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query("UPDATE design_systems SET tokens_json = $2 WHERE id = $1")
            .bind(ds_id)
            .bind(json!({ "color": { "primary": "#16a34a", "background": "#ecfdf5" } }))
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }
    let messages = fx.chat_messages(chat).await?;
    let assistant_id = Fx::assistant_message_id(&messages, "print")?;
    let (status, value) = fx
        .save_artifact(
            chat,
            &assistant_id,
            0,
            json!({
                "fence": {
                    "kind": "code", "language": "python",
                    "title": "Script", "body": "print('hi')"
                }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let prism_id: Uuid = serde_json::from_value(value.get("prismId").cloned().ok_or("prism id")?)?;
    let (status, detail) = fx
        .call(
            Method::GET,
            &format!("/v1/prisms/{prism_id}"),
            &fx.tok_owner,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail
            .pointer("/versions/0/resolvedTheme/--ds-accent")
            .and_then(Value::as_str),
        Some("#b45309"),
        "the turn's pinned snapshot is carried: {detail}"
    );
    let users = user_rows(&messages);
    assert_eq!(
        users
            .first()
            .and_then(|m| m.pointer("/requestContext/designSystemId"))
            .and_then(Value::as_str),
        Some(ds_id.to_string().as_str())
    );
    Ok(())
}
