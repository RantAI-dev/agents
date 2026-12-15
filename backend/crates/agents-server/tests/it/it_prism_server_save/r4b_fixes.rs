//! Integration tests for Worker R4b fixes on legacy reconciliation authz and strict
//! repaired-predecessor digest verification.
use super::*;

#[tokio::test]
async fn legacy_reconciliation_denies_revoked_prism_access() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let collab = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'CollabR4b')")
        .bind(collab.as_uuid())
        .bind(format!(
            "{}-collab-r4b@prism-save.local",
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
        .bind(format!("member-r4b-{}", collab.as_uuid().simple()))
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

    let svg_body =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"16\" height=\"16\"/></svg>";
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "svg",
                "title": "Legacy Shared SVG",
                "entryFile": "image.svg",
                "bodyContent": svg_body,
                "files": [{
                    "path": "image.svg",
                    "contentType": "image/svg+xml",
                    "sizeBytes": svg_body.len(),
                    "sha256Hex": sha256_hex(svg_body),
                }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let prism_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("prism id missing")?)?;

    // Grant edit access, seed a collaborator chat + message + legacy `a-...` occurrence (no
    // canonical UUID occurrence and no binding yet), then revoke access.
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

    let (status, chat_val) = fx
        .call(
            Method::POST,
            "/v1/chats",
            &tok_collab,
            Some(json!({ "title": "Legacy collab chat" })),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{chat_val}");
    let collab_chat: Uuid =
        serde_json::from_value(chat_val.get("id").cloned().ok_or("chat id missing")?)?;
    let collab_msg = Uuid::now_v7();
    let content = tag("legacy", "svg", "Legacy Shared SVG", svg_body);
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, finish_outcome, created_at) \
             VALUES ($1, $2, $3, 1, 'assistant', to_jsonb($4::text), 'active', 'completed', now() - interval '10 seconds')",
        )
        .bind(collab_msg)
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(&content)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id, created_at) \
             VALUES ($1, $2, 'a-legacy-1', 0, 'legacy', $3, 1, $4, 'saved', $5, now())",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(prism_id)
        .bind(sha256_hex(svg_body))
        .bind(collab.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Revoke collaborator's grant.
    let (status, revoke_val) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/grants/{collab}"),
            &fx.tok_owner,
            None,
        )
        .await?;
    assert!(status.is_success(), "{status} {revoke_val}");

    // Legacy reconciliation must deny with 404 and MUST NOT create a binding or canonical occurrence.
    let (status, val) = fx
        .save(&tok_collab, collab_chat, collab_msg, 0, json!({}))
        .await?;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "revoked collaborator must not reconcile legacy occurrence: {val}"
    );
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
        let canonical_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM chat_prism_occurrences \
             WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(collab_msg.to_string())
        .fetch_one(tx.conn())
        .await?;
        let binding_count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM chat_prism_bindings \
             WHERE tenant_id = $1 AND chat_id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        assert_eq!(canonical_count, 0, "must not insert canonical occurrence");
        assert_eq!(binding_count, 0, "must not rewrite chat_prism_bindings");
    }

    // Positive control: re-grant view access -> legacy reconciliation succeeds.
    let (status, regrant_val) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            &fx.tok_owner,
            Some(json!({
                "principalKind": "user",
                "principalId": collab,
                "accessLevel": "view"
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{regrant_val}");
    let (status, val) = fx
        .save(&tok_collab, collab_chat, collab_msg, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{val}");
    let reconciled: SaveChatPrismResponse = serde_json::from_value(val)?;
    assert_eq!(reconciled.prism_id, prism_id);
    assert_eq!(reconciled.latest_version, 1);
    Ok(())
}

#[tokio::test]
async fn repaired_replay_accepts_exact_predecessor_and_rejects_earlier_version() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(false).await?;
    let body_v1 = "<p>V1_UNRELATED_EARLIER</p>";
    let body_v2 = "<p>V2_EXACT_PREDECESSOR</p>";
    let body_v3 = "<p>V3_REPAIRED_OUTPUT</p>";

    // Create a Prism with v1 (unrelated earlier), v2 (exact predecessor), and v3 (repaired).
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "html",
                "title": "Repaired Replay",
                "entryFile": "index.html",
                "bodyContent": body_v1,
                "files": [{
                    "path": "index.html",
                    "contentType": "text/html",
                    "sizeBytes": body_v1.len(),
                    "sha256Hex": sha256_hex(body_v1),
                }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    let prism_id: Uuid =
        serde_json::from_value(created.get("id").cloned().ok_or("prism id missing")?)?;
    for (expected, body) in [(1_i32, body_v2), (2_i32, body_v3)] {
        let (status, ver) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                &fx.tok_owner,
                Some(json!({
                    "bodyContent": body,
                    "expectedBaseVersion": expected
                })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{ver}");
    }

    // Assistant message contains both v1 and v2 fence text; occurrence 0 was repaired from v2 -> v3.
    let content = format!("```html\n{body_v1}\n```\n\n```html\n{body_v2}\n```");
    let message = fx
        .message(chat, &content, "active", None, Some("completed"))
        .await?;
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, repair_status, repaired_from_version, actor_user_id) \
             VALUES ($1, $2, $3, 0, 'repaired-slug', $4, 3, $5, 'saved', 'repaired', 2, $6)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(message.to_string())
        .bind(prism_id)
        .bind(sha256_hex(body_v3))
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Positive control: replaying with exact predecessor v2 succeeds and returns v3.
    let (status, ok_val) = fx
        .save(
            &fx.tok_owner,
            chat,
            message,
            0,
            json!({ "fence": { "kind": "html", "title": "Repaired", "body": body_v2 } }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{ok_val}");
    let replayed: SaveChatPrismResponse = serde_json::from_value(ok_val)?;
    assert_eq!(replayed.prism_id, prism_id);
    assert_eq!(replayed.occurrence.version, 3);

    // Unrelated earlier version v1 must be rejected with 400 InvalidRequest.
    let (status, bad_val) = fx
        .save(
            &fx.tok_owner,
            chat,
            message,
            0,
            json!({ "fence": { "kind": "html", "title": "Repaired", "body": body_v1 } }),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "unrelated historical v1 must be rejected on repaired replay: {bad_val}"
    );
    Ok(())
}
