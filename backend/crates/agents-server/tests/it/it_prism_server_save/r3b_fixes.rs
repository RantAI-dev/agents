//! Integration tests for Worker R3b fixes on manual save, concurrency, replay, authz, and model persistence.
use super::*;

#[tokio::test]
async fn concurrent_saves_of_unseen_slug_create_two_distinct_prisms() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let msg1: Uuid;
    let msg2: Uuid;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let ctx = json!({ "prismRefs": [] });
        for (seq, role, content, req_ctx) in [
            (1_i64, "user", "first".to_owned(), Some(ctx.clone())),
            (
                2_i64,
                "assistant",
                tag("chart", "html", "Chart A", "<h1>ALPHA</h1>"),
                None,
            ),
            (3_i64, "user", "second".to_owned(), Some(ctx)),
            (
                4_i64,
                "assistant",
                tag("chart", "html", "Chart B", "<h1>BETA</h1>"),
                None,
            ),
        ] {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO chat_messages \
                   (id, tenant_id, session_id, seq, role, content, status, finish_outcome, request_context) \
                 VALUES ($1, $2, $3, $4, $5, to_jsonb($6::text), 'active', 'completed', $7)",
            )
            .bind(id)
            .bind(fx.tenant_a.as_uuid())
            .bind(chat)
            .bind(seq)
            .bind(role)
            .bind(content)
            .bind(req_ctx)
            .execute(tx.conn())
            .await?;
            if seq == 2 {
                // captured below
            }
        }
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM chat_messages WHERE tenant_id = $1 AND session_id = $2 \
             AND role = 'assistant' ORDER BY seq ASC",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .fetch_all(tx.conn())
        .await?;
        msg1 = *ids.first().ok_or("msg1 missing")?;
        msg2 = *ids.get(1).ok_or("msg2 missing")?;
        tx.commit().await?;
    }

    let (res1, res2) = tokio::join!(
        fx.save(&fx.tok_owner, chat, msg1, 0, json!({})),
        fx.save(&fx.tok_owner, chat, msg2, 0, json!({})),
    );
    let (s1, v1) = res1?;
    let (s2, v2) = res2?;
    assert_eq!(s1, StatusCode::OK, "{v1}");
    assert_eq!(s2, StatusCode::OK, "{v2}");
    let r1: SaveChatPrismResponse = serde_json::from_value(v1)?;
    let r2: SaveChatPrismResponse = serde_json::from_value(v2)?;
    assert_ne!(
        r1.prism_id, r2.prism_id,
        "two concurrent unseen-slug saves must create two distinct Prisms"
    );
    assert_eq!(r1.latest_version, 1);
    assert_eq!(r2.latest_version, 1);
    assert_ne!(r1.binding_key, r2.binding_key);
    for key in [&r1.binding_key, &r2.binding_key] {
        assert!(key.len() <= 64, "binding key too long: {key}");
        assert_eq!(
            agents_sandbox::artifact_tags::slugify(key),
            *key,
            "binding key must round-trip through slugify: {key}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn fence_replay_disagreeing_with_recorded_occurrence_is_rejected() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let body_one = "<p>FIRST_FENCE</p>";
    let body_two = "<p>SECOND_FENCE</p>";
    let content = format!("```html\n{body_one}\n```\n\n```html\n{body_two}\n```");
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;

    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            message,
            0,
            json!({
                "fence": { "kind": "html", "title": "One", "body": body_one }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let first: SaveChatPrismResponse = serde_json::from_value(value)?;

    // Positive control: replaying the exact same fence succeeds and returns the same Prism.
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            message,
            0,
            json!({
                "fence": { "kind": "html", "title": "One", "body": body_one }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let replay: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(replay.prism_id, first.prism_id);
    assert_eq!(replay.occurrence.version, 1);

    // Mismatched body at the same ordinal must be rejected.
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            message,
            0,
            json!({
                "fence": { "kind": "html", "title": "Two", "body": body_two }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("invalid_request")
    );

    // Mismatched kind at the same ordinal must be rejected.
    let (status, value) = fx
        .save(
            &fx.tok_owner,
            chat,
            message,
            0,
            json!({
                "fence": { "kind": "svg", "title": "One", "body": body_one }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    Ok(())
}

#[tokio::test]
async fn revoked_prism_access_hides_diagnostics_from_registry_and_replay() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    // Create a non-admin collaborator in tenant_a so resource grants strictly govern prism.view.
    let collab = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'Collab')")
        .bind(collab.as_uuid())
        .bind(format!(
            "{}-collab@prism-save.local",
            collab.as_uuid().simple()
        ))
        .execute(fx.migrator.raw_pool())
        .await?;
    {
        let mut tx = fx
            .migrator
            .begin_tenant(fx.tenant_a, Some(fx.owner))
            .await?;
        sqlx::query(
            "INSERT INTO tenant_memberships (id, tenant_id, user_id, role_slug, status) \
             VALUES ($1, $2, $3, 'member', 'active')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(collab.as_uuid())
        .execute(tx.conn())
        .await?;
        let role_id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO org_roles (id, tenant_id, slug, name, permissions) \
             VALUES ($1, $2, $3, 'Member', ARRAY['prism.view', 'prism.edit'])",
        )
        .bind(role_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(format!("member-{}", collab.as_uuid().simple()))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO role_assignments (id, tenant_id, user_id, role_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(collab.as_uuid())
        .bind(role_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let tok_collab = token(&fx.pool, fx.tenant_a, collab).await?;

    // Owner creates a valid SVG Prism and grants collaborator edit access.
    let valid_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "svg",
                "title": "Shared SVG",
                "entryFile": "image.svg",
                "bodyContent": valid_svg,
                "files": [{
                    "path": "image.svg",
                    "contentType": "image/svg+xml",
                    "sizeBytes": valid_svg.len(),
                    "sha256Hex": sha256_hex(valid_svg),
                }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let prism_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("prism id missing")?)?;

    let (status, grant_val) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            &fx.tok_owner,
            Some(json!({
                "principalKind": "user",
                "principalId": collab,
                "accessLevel": "edit"
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{grant_val}");

    // Collaborator creates a chat, binds the shared Prism, and saves an occurrence pointing to it.
    let (status, chat_val) = fx
        .call(
            Method::POST,
            "/v1/chats",
            &tok_collab,
            Some(json!({ "title": "Collab chat" })),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{chat_val}");
    let collab_chat: Uuid =
        serde_json::from_value(chat_val.get("id").cloned().ok_or("chat id missing")?)?;
    let collab_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"4\"/></svg>";
    let collab_msg = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
        sqlx::query(
            "INSERT INTO chat_prism_bindings \
               (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
             VALUES ($1, $2, 'shared', $3, 'svg', 1, $4, now())",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(prism_id)
        .bind(sha256_hex(valid_svg))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, finish_outcome) \
             VALUES ($1, $2, $3, 1, 'assistant', to_jsonb($4::text), 'active', 'completed')",
        )
        .bind(collab_msg)
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(tag("shared", "svg", "Shared SVG", collab_svg))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (status, saved_val) = fx
        .save(&tok_collab, collab_chat, collab_msg, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{saved_val}");

    // Owner saves a failing version with a distinctive error diagnostic.
    let broken_svg = "<svg><secret_unclosed_tag></svg>";
    let (status, bad_val) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            &fx.tok_owner,
            Some(json!({ "bodyContent": broken_svg, "expectedBaseVersion": 2 })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{bad_val}");
    assert_eq!(
        bad_val.get("validationStatus").and_then(Value::as_str),
        Some("invalid")
    );

    // Positive control: while granted, collaborator sees the binding diagnostics and can replay.
    let (status, reg_before) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{collab_chat}/prisms"),
            &tok_collab,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{reg_before}");
    let reg_before: ChatPrismRegistryDto = serde_json::from_value(reg_before)?;
    let b_before = reg_before.bindings.first().ok_or("binding before")?;
    assert_eq!(b_before.validation_status, "invalid");
    assert!(!b_before.validation_diagnostics.is_empty());
    assert_eq!(b_before.current_version, Some(3));
    let (status, replay_before) = fx
        .save(&tok_collab, collab_chat, collab_msg, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{replay_before}");

    // Revoke collaborator's grant.
    let (status, rev_val) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/grants/{collab}"),
            &fx.tok_owner,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{rev_val}");

    // After revocation: registry MUST NOT leak diagnostics or current_version, and replay is 404.
    let (status, reg_after) = fx
        .call(
            Method::GET,
            &format!("/v1/chats/{collab_chat}/prisms"),
            &tok_collab,
            None,
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{reg_after}");
    let reg_after: ChatPrismRegistryDto = serde_json::from_value(reg_after)?;
    let b_after = reg_after.bindings.first().ok_or("binding after")?;
    assert_eq!(b_after.status, "failed");
    assert_eq!(b_after.current_version, None);
    assert_eq!(b_after.validation_status, "unchecked");
    assert!(b_after.validation_diagnostics.is_empty());
    let o_after = reg_after.occurrences.first().ok_or("occurrence after")?;
    assert_eq!(o_after.status, "failed");
    assert_eq!(o_after.validation_status, "unchecked");
    assert!(o_after.validation_diagnostics.is_empty());

    let (status, replay_after) = fx
        .save(&tok_collab, collab_chat, collab_msg, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND, "{replay_after}");
    Ok(())
}

#[tokio::test]
async fn studio_ai_version_persists_and_returns_model() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let v1_body =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"5\" height=\"5\"/></svg>";
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "svg",
                "title": "Model Test",
                "entryFile": "image.svg",
                "bodyContent": v1_body,
                "files": [{
                    "path": "image.svg",
                    "contentType": "image/svg+xml",
                    "sizeBytes": v1_body.len(),
                    "sha256Hex": sha256_hex(v1_body),
                }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let prism_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("prism id missing")?)?;

    let v2_body = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"8\"/></svg>";
    let (status, v2) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            &fx.tok_owner,
            Some(json!({
                "bodyContent": v2_body,
                "origin": "ai",
                "model": "prime",
                "expectedBaseVersion": 1
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{v2}");
    assert_eq!(v2.get("model").and_then(Value::as_str), Some("prime"));

    let detail = fx.prism(prism_id).await?;
    let v1_row = detail
        .versions
        .iter()
        .find(|v| v.version == 1)
        .ok_or("v1")?;
    let v2_row = detail
        .versions
        .iter()
        .find(|v| v.version == 2)
        .ok_or("v2")?;
    assert_eq!(v1_row.model, None);
    assert_eq!(v2_row.model.as_deref(), Some("prime"));
    Ok(())
}
