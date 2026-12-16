//! Integration tests for Worker R6b fixes (Astra Round 5 re-review findings):
//! - Finding #1: `0061 -> latest` and `0062 -> latest` upgrades via `DbPool::migrate()`
//! - Finding #2: Suspended collaborators cannot claim, be selected for stranded, or publish repairs
//! - Finding #3: Concurrent grant revocation / downgrade & message withdrawal serialize with
//!   `store_repaired` via row locks
//! - Finding #6-backend: Replaying a saved raw fence from a truncated answer without
//!   `keepIncomplete`, and saving/replaying CRLF multiline fences with LF-normalized body
//! - Finding #7: Manual save restore eligibility counts only saveable non-draft artifacts
#[path = "r7b_fixes.rs"]
mod r7b_fixes;

use super::*;

use agents_auth::sessions::{ActorRef, Principal};
use agents_server::routes_prisms_billing::{prism_checks, prism_repair};

fn svg_tag(id: &str, body: &str) -> String {
    format!("<rantai-artifact id=\"{id}\" kind=\"svg\" title=\"SVG\">{body}</rantai-artifact>")
}

async fn seed_repairing_occurrence(
    fx: &Fx,
    actor: UserId,
    chat_id: Uuid,
    seq: i64,
    prism_id: Uuid,
    version: i32,
    body_sha: &str,
) -> TestResult<(Uuid, chrono::DateTime<chrono::Utc>)> {
    let msg_id = Uuid::now_v7();
    let claimed_at = chrono::Utc::now();
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(actor)).await?;
    sqlx::query(
        "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, status) \
         VALUES ($1, $2, $3, $4, 'assistant', '\"<svg/>\"'::jsonb, 'active')",
    )
    .bind(msg_id)
    .bind(fx.tenant_a.as_uuid())
    .bind(chat_id)
    .bind(seq)
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO chat_prism_occurrences \
           (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
            outcome, actor_user_id, repair_status, repair_claimed_at) \
         VALUES ($1, $2, $3, 0, 'race-svg', $4, $5, $6, 'saved', $7, 'repairing', $8)",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat_id)
    .bind(msg_id.to_string())
    .bind(prism_id)
    .bind(version)
    .bind(body_sha)
    .bind(actor.as_uuid())
    .bind(claimed_at)
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((msg_id, claimed_at))
}

async fn make_svg_prism(fx: &Fx, title: &str, body: &str) -> TestResult<Uuid> {
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "svg",
                "title": title,
                "entryFile": "image.svg",
                "bodyContent": body,
                "files": [{
                    "path": "image.svg",
                    "contentType": "image/svg+xml",
                    "sizeBytes": body.len(),
                    "sha256Hex": sha256_hex(body),
                }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    Ok(serde_json::from_value(
        created.get("id").cloned().ok_or("prism id missing")?,
    )?)
}

async fn studio_svg_version(fx: &Fx, prism: Uuid, body: &str, expected: i64) -> TestResult<()> {
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/versions"),
            &fx.tok_owner,
            Some(json!({
                "entryFile": "image.svg",
                "bodyContent": body,
                "files": [{
                    "path": "image.svg",
                    "contentType": "image/svg+xml",
                    "sizeBytes": body.len(),
                    "sha256Hex": sha256_hex(body),
                }]
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value.get("version").and_then(Value::as_i64),
        Some(expected),
        "{value}"
    );
    Ok(())
}

async fn create_collaborator(fx: &Fx, label: &str) -> TestResult<(UserId, String)> {
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;
    let collab = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, $3)")
        .bind(collab.as_uuid())
        .bind(format!(
            "{}-{label}@prism-turn.local",
            collab.as_uuid().simple()
        ))
        .bind(label)
        .execute(migrator.raw_pool())
        .await?;
    {
        let mut tx = migrator.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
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
        .bind(format!("member-{label}-{}", collab.as_uuid().simple()))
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
    Ok((collab, tok_collab))
}

// Note: The isolated `0061 -> latest` and `0062 -> latest` throwaway-DB upgrade test lives in
// `r7b_fixes.rs` to keep every Rust test file well under the 1,000-line limit.

#[tokio::test]
async fn suspended_collaborator_cannot_publish_in_flight_or_stranded_repair() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (collab, tok_collab) = create_collaborator(&fx, "r6b-suspend").await?;
    let v1_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let prism_id = make_svg_prism(&fx, "Suspendable SVG", v1_svg).await?;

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

    let collab_chat = fx.chat(&tok_collab, false).await?;
    let repair_gate = Arc::new(Barrier::new(2));
    fx.stub.enqueue(&svg_tag("doc", "<svg><rect></svg>"))?;
    fx.stub.enqueue_gated(
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"24\" height=\"24\"/></svg>",
        Arc::clone(&repair_gate),
    )?;

    let (status, text) = fx
        .post_message(
            &tok_collab,
            collab_chat,
            json!({
                "content": "update the svg",
                "prismIntent": { "edit": { "prismId": prism_id, "version": 1 } }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");

    // Wait until repair has claimed and entered the LLM call.
    fx.stub.wait_captured(2).await?;

    // Suspend collaborator membership while retaining role_assignments AND resource_grants!
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;
    {
        let mut tx = migrator.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE tenant_memberships SET status = 'suspended' \
             WHERE tenant_id = $1 AND user_id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Release valid repair reply; `store_repaired` must refuse and fail the claim.
    repair_gate.wait().await;

    let mut final_occ_status: Option<String> = None;
    for _ in 0..150 {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
        let status_opt: Option<String> = sqlx::query_scalar(
            "SELECT repair_status FROM chat_prism_occurrences \
             WHERE tenant_id = $1 AND chat_id = $2 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .fetch_optional(tx.conn())
        .await?
        .flatten();
        tx.commit().await?;
        if status_opt.as_deref() == Some("failed") {
            final_occ_status = status_opt;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        final_occ_status.as_deref(),
        Some("failed"),
        "suspended collaborator repair must fail, not publish"
    );
    assert_eq!(
        fx.versions(prism_id).await?.len(),
        2,
        "suspended collaborator must NOT publish repaired v3"
    );

    // Also verify stranded-repair selection skips the suspended collaborator even when
    // `repair_status` is reset to NULL and the grace period has elapsed.
    {
        let mut tx = migrator.begin_tenant(fx.tenant_a, Some(collab)).await?;
        sqlx::query(
            "UPDATE chat_prism_occurrences SET repair_status = NULL, repair_claimed_at = NULL \
             WHERE tenant_id = $1 AND chat_id = $2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "UPDATE prism_versions SET validation_checked_at = now() - interval '10 seconds' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 2",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let claimed = prism_checks::run_next_prism_check(&fx.state, Some(fx.tenant_a))
        .await
        .map_err(|e| format!("run_next_prism_check failed: {e:?}"))?;
    assert!(
        !claimed,
        "stranded repair sweep must skip suspended collaborator"
    );
    assert_eq!(
        fx.versions(prism_id).await?.len(),
        2,
        "stranded repair sweep must not publish for suspended collaborator"
    );
    Ok(())
}

#[tokio::test]
async fn grant_revocation_and_downgrade_serialize_with_store_repaired_prism_lock() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (collab, tok_collab) = create_collaborator(&fx, "r6b-race").await?;
    let v1_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let prism_id = make_svg_prism(&fx, "Race SVG", v1_svg).await?;

    let (status, _) = fx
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
    assert_eq!(status, StatusCode::OK);

    // 1. Prove `DELETE /v1/prisms/{id}/grants/{collab}` acquires `FOR UPDATE` on `prisms`.
    let mut lock_tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let _: i32 =
        sqlx::query_scalar("SELECT 1 FROM prisms WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_id)
            .fetch_one(lock_tx.conn())
            .await?;

    let app_for_del = fx.app.clone();
    let tok_for_del = fx.tok_owner.clone();
    let del_handle = tokio::spawn(async move {
        call(
            &app_for_del,
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/grants/{collab}"),
            &tok_for_del,
            None,
        )
        .await
        .map(|resp| resp.status())
        .map_err(|e| e.to_string())
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !del_handle.is_finished(),
        "DELETE /grants must block while another transaction holds prisms FOR UPDATE"
    );
    lock_tx.commit().await?;
    let del_status = del_handle
        .await
        .map_err(|e| format!("join error: {e}"))?
        .map_err(|e| format!("delete call error: {e}"))?;
    assert_eq!(del_status, StatusCode::NO_CONTENT);

    // 2. Re-grant edit and prove `POST /v1/prisms/{id}/grants` downgrade also acquires `FOR UPDATE`.
    let (status, _) = fx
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
    assert_eq!(status, StatusCode::OK);

    let mut lock_tx2 = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let _: i32 =
        sqlx::query_scalar("SELECT 1 FROM prisms WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_id)
            .fetch_one(lock_tx2.conn())
            .await?;

    let app_for_down = fx.app.clone();
    let tok_for_down = fx.tok_owner.clone();
    let down_handle = tokio::spawn(async move {
        call(
            &app_for_down,
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            &tok_for_down,
            Some(json!({
                "principalKind": "user",
                "principalId": collab,
                "accessLevel": "view"
            })),
        )
        .await
        .map(|resp| resp.status())
        .map_err(|e| e.to_string())
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !down_handle.is_finished(),
        "POST /grants downgrade must block while another transaction holds prisms FOR UPDATE"
    );
    lock_tx2.commit().await?;
    let down_status = down_handle
        .await
        .map_err(|e| format!("join error: {e}"))?
        .map_err(|e| format!("downgrade call error: {e}"))?;
    assert_eq!(down_status, StatusCode::OK);

    // 3. Barrier-controlled race between `store_repaired` and `DELETE /grants/{collab}`.
    let (status, _) = fx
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
    assert_eq!(status, StatusCode::OK);

    let collab_chat = fx.chat(&tok_collab, false).await?;
    let v1_sha = sha256_hex(v1_svg);
    let (msg_id, claimed_at) =
        seed_repairing_occurrence(&fx, collab, collab_chat, 1, prism_id, 1, &v1_sha).await?;

    // 3a. Deterministic lock-boundary race: `store_repaired` holds `session/message -> prism`
    // locks first; `DELETE /grants/{collab}` MUST block until `store_repaired` commits v2.
    let locked_b = Arc::new(Barrier::new(2));
    let release_b = Arc::new(Barrier::new(2));
    let state_clone = fx.state.clone();
    let collab_principal = Principal::background(ActorRef::new(fx.tenant_a, collab));
    let repaired_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"12\"/></svg>".to_owned();
    let repair_handle = tokio::spawn({
        let lb = Arc::clone(&locked_b);
        let rb = Arc::clone(&release_b);
        let msg_str = msg_id.to_string();
        let svg = repaired_svg.clone();
        async move {
            prism_repair::store_repaired_with_barriers_for_test(
                &state_clone,
                &collab_principal,
                collab_chat,
                msg_str,
                0,
                prism_id,
                1,
                "svg",
                "image.svg",
                &svg,
                claimed_at,
                Some((prism_repair::RepairBarrierStage::AfterPrismLock, lb, rb)),
            )
            .await
        }
    });
    locked_b.wait().await;
    let revoke_handle = tokio::spawn({
        let app_race = fx.app.clone();
        let tok_race = fx.tok_owner.clone();
        async move {
            call(
                &app_race,
                Method::DELETE,
                &format!("/v1/prisms/{prism_id}/grants/{collab}"),
                &tok_race,
                None,
            )
            .await
            .map(|resp| resp.status())
            .map_err(|e| e.to_string())
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !revoke_handle.is_finished(),
        "DELETE /grants must block while store_repaired holds prisms FOR UPDATE"
    );
    release_b.wait().await;
    assert!(
        repair_handle.await?,
        "store_repaired holding lock first must publish v2"
    );
    assert_eq!(revoke_handle.await??, StatusCode::NO_CONTENT);
    assert_eq!(fx.versions(prism_id).await?.len(), 2);

    // 3b. Deterministic lock-boundary race on a FRESH `repairing` occurrence: revocation holds
    // `prisms FOR UPDATE` first and commits while `store_repaired` waits -> MUST return false.
    let (status, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            &fx.tok_owner,
            Some(json!({ "principalKind": "user", "principalId": collab, "accessLevel": "edit" })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    let v2_sha = sha256_hex(&repaired_svg);
    let (msg_id_3b, claimed_at_3b) =
        seed_repairing_occurrence(&fx, collab, collab_chat, 2, prism_id, 2, &v2_sha).await?;
    let mut rev_tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    sqlx::query("SELECT 1 FROM prisms WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .fetch_one(rev_tx.conn())
        .await?;
    sqlx::query(
        "DELETE FROM resource_grants WHERE tenant_id = $1 AND resource_kind = 'prism' \
         AND resource_id = $2 AND principal_id = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .bind(collab.as_uuid())
    .execute(rev_tx.conn())
    .await?;
    let waiting_repair = tokio::spawn({
        let st = fx.state.clone();
        let pr = Principal::background(ActorRef::new(fx.tenant_a, collab));
        let msg_str = msg_id_3b.to_string();
        let svg = repaired_svg.clone();
        async move {
            prism_repair::store_repaired_for_test(
                &st,
                &pr,
                collab_chat,
                msg_str,
                0,
                prism_id,
                2,
                "svg",
                "image.svg",
                &svg,
                claimed_at_3b,
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !waiting_repair.is_finished(),
        "store_repaired must block on prisms FOR UPDATE"
    );
    rev_tx.commit().await?;
    assert!(
        !waiting_repair.await?,
        "revocation committed first must block repair publication"
    );
    assert_eq!(fx.versions(prism_id).await?.len(), 2);

    // 3c. Deterministic lock-boundary race on a FRESH `repairing` occurrence: concurrent message
    // withdrawal holds the row lock first and commits `'retracted'` -> MUST return false.
    let (status, _) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/grants"),
            &fx.tok_owner,
            Some(json!({ "principalKind": "user", "principalId": collab, "accessLevel": "edit" })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK);
    let (msg_id_3c, claimed_at_3c) =
        seed_repairing_occurrence(&fx, collab, collab_chat, 3, prism_id, 2, &v2_sha).await?;
    let mut withdraw_tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
    sqlx::query(
        "UPDATE chat_messages SET status = 'retracted' \
         WHERE tenant_id = $1 AND session_id = $2 AND id = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(collab_chat)
    .bind(msg_id_3c)
    .execute(withdraw_tx.conn())
    .await?;
    let waiting_withdraw = tokio::spawn({
        let st = fx.state.clone();
        let pr = Principal::background(ActorRef::new(fx.tenant_a, collab));
        let msg_str = msg_id_3c.to_string();
        let svg = repaired_svg.clone();
        async move {
            prism_repair::store_repaired_for_test(
                &st,
                &pr,
                collab_chat,
                msg_str,
                0,
                prism_id,
                2,
                "svg",
                "image.svg",
                &svg,
                claimed_at_3c,
            )
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !waiting_withdraw.is_finished(),
        "store_repaired must block on chat_messages FOR SHARE"
    );
    withdraw_tx.commit().await?;
    assert!(
        !waiting_withdraw.await?,
        "committed message withdrawal must block repair publication"
    );
    assert_eq!(fx.versions(prism_id).await?.len(), 2);

    // 3d. Positive control on a fresh `repairing` occurrence: with grant intact and message active,
    // `store_repaired` MUST succeed and publish v3.
    let (msg_id_3d, claimed_at_3d) =
        seed_repairing_occurrence(&fx, collab, collab_chat, 4, prism_id, 2, &v2_sha).await?;
    let v3_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"16\"/></svg>";
    let published_v3 = prism_repair::store_repaired_for_test(
        &fx.state,
        &Principal::background(ActorRef::new(fx.tenant_a, collab)),
        collab_chat,
        msg_id_3d.to_string(),
        0,
        prism_id,
        2,
        "svg",
        "image.svg",
        v3_svg,
        claimed_at_3d,
    )
    .await;
    assert!(
        published_v3,
        "positive control: unrevoked active occurrence must publish v3"
    );
    assert_eq!(fx.versions(prism_id).await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn truncated_saved_fence_replays_without_keep_incomplete_and_crlf_fence_normalizes()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;

    // Part A: complete raw fence inside a truncated answer, kept via `keepIncomplete: true`,
    // then replayed on reload WITHOUT `keepIncomplete`.
    let fence_body = "<div>Kept from truncated answer</div>\n<p>Line two</p>";
    let truncated_reply = format!("Here is a page:\n```html\n{fence_body}\n```\nAnd more text...");
    fx.stub.enqueue_raw(&sse_deltas(
        &[json!({ "content": truncated_reply })],
        Some("length"),
    ))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({ "content": "build a quick html page" }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");

    let truncated_msg: Uuid = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM chat_messages \
             WHERE tenant_id = $1 AND session_id = $2 AND role = 'assistant' \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        id
    };

    // Unsaved truncated fence without `keepIncomplete` must still be rejected.
    let (status, rejected) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": truncated_msg,
                "ordinal": 0,
                "fence": {
                    "kind": "html",
                    "title": "Truncated Fence",
                    "body": fence_body
                }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(
        rejected.pointer("/error/code").and_then(Value::as_str),
        Some("prism_answer_truncated"),
        "{rejected}"
    );

    // Saving with `keepIncomplete: true` succeeds.
    let (status, kept) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": truncated_msg,
                "ordinal": 0,
                "keepIncomplete": true,
                "fence": {
                    "kind": "html",
                    "title": "Truncated Fence",
                    "body": fence_body
                }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{kept}");
    let kept_prism_id = kept.get("prismId").and_then(Value::as_str).unwrap_or("");
    assert!(!kept_prism_id.is_empty(), "{kept}");

    // Reload replay WITHOUT `keepIncomplete` MUST succeed and return the saved version!
    let (status, replayed) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": truncated_msg,
                "ordinal": 0,
                "fence": {
                    "kind": "html",
                    "title": "Truncated Fence",
                    "body": fence_body
                }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(
        replayed.get("prismId").and_then(Value::as_str),
        Some(kept_prism_id)
    );
    assert_eq!(
        replayed
            .pointer("/occurrence/version")
            .and_then(Value::as_i64),
        Some(1),
        "{replayed}"
    );
    assert_eq!(
        replayed.get("latestVersion").and_then(Value::as_i64),
        Some(1),
        "{replayed}"
    );

    // Part B: multiline CRLF fence in stored message saved & replayed with `\n`-normalized body.
    let crlf_reply = "Draft:\r\n```html\r\n<div>CRLF line 1</div>\r\n<p>CRLF line 2</p>\r\n```\r\n";
    let lf_body = "<div>CRLF line 1</div>\n<p>CRLF line 2</p>";
    fx.stub.enqueue(crlf_reply)?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({ "content": "show crlf html snippet" }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: done"), "{text}");

    let crlf_msg: Uuid = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM chat_messages \
             WHERE tenant_id = $1 AND session_id = $2 AND role = 'assistant' \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        id
    };

    let (status, crlf_saved) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": crlf_msg,
                "ordinal": 0,
                "fence": {
                    "kind": "html",
                    "title": "CRLF Fence",
                    "body": lf_body
                }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{crlf_saved}");
    let crlf_prism_id = crlf_saved
        .get("prismId")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(!crlf_prism_id.is_empty(), "{crlf_saved}");

    let (status, crlf_replayed) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": crlf_msg,
                "ordinal": 0,
                "fence": {
                    "kind": "html",
                    "title": "CRLF Fence",
                    "body": lf_body
                }
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{crlf_replayed}");
    assert_eq!(
        crlf_replayed.get("prismId").and_then(Value::as_str),
        Some(crlf_prism_id)
    );
    assert_eq!(
        crlf_replayed
            .pointer("/occurrence/version")
            .and_then(Value::as_i64),
        Some(1),
        "{crlf_replayed}"
    );
    assert_eq!(
        crlf_replayed.get("latestVersion").and_then(Value::as_i64),
        Some(1),
        "{crlf_replayed}"
    );
    Ok(())
}

#[tokio::test]
async fn manual_restore_ignores_trailing_incomplete_artifact_tag_in_artifact_total() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let v1_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let v2_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"20\" height=\"20\"/></svg>";
    let restored_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"11\" height=\"11\"/></svg>";

    // Create Prism A inside this chat so `"prism-a"` is bound to Prism A, then advance it to v2.
    fx.stub.enqueue(&svg_tag("prism-a", v1_svg))?;
    fx.turn(
        chat,
        json!({
            "content": "create prism A",
            "prismIntent": { "create": { "kind": "svg" } }
        }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let prism_a: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism_a id missing")?,
    )?;
    studio_svg_version(&fx, prism_a, v2_svg, 2).await?;

    // Truncated restore turn: 1 complete bound artifact for Prism A + 1 trailing incomplete tag.
    let reply = format!(
        "{}\n<rantai-artifact id=\"trailing\" kind=\"svg\" title=\"Trailing\"><svg><rect",
        svg_tag("prism-a", restored_svg),
    );
    fx.stub
        .enqueue_raw(&sse_deltas(&[json!({ "content": reply })], Some("length")))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "restore v1 of prism A",
                "prismIntent": { "edit": { "prismId": prism_a, "version": 1, "restore": true } }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");

    let msg_id: Uuid = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM chat_messages \
             WHERE tenant_id = $1 AND session_id = $2 AND role = 'assistant' \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        id
    };

    // Manual keep of ordinal 0 must recognize `artifact_total == 1` (ignoring the trailing
    // incomplete tag) and allow explicit restore onto Prism A (v3) without 409 Conflict!
    let (status, saved) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": msg_id,
                "ordinal": 0,
                "keepIncomplete": true
            })),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "manual keep with 1 saveable artifact + 1 incomplete tag must restore Prism A: {saved}"
    );
    assert_eq!(
        saved.get("prismId").and_then(Value::as_str),
        Some(prism_a.to_string().as_str())
    );
    assert_eq!(saved.get("latestVersion").and_then(Value::as_i64), Some(3));
    Ok(())
}
