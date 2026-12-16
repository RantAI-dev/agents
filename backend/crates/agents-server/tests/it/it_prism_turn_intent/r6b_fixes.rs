//! Integration tests for Worker R6b fixes (Astra Round 5 re-review findings):
//! - Finding #1: `0061 -> latest` and `0062 -> latest` upgrades via `DbPool::migrate()`
//! - Finding #2: Suspended collaborators cannot claim, be selected for stranded, or publish repairs
//! - Finding #3: Concurrent grant revocation / downgrade & message withdrawal serialize with
//!   `store_repaired` via row locks
//! - Finding #6-backend: Replaying a saved raw fence from a truncated answer without
//!   `keepIncomplete`, and saving/replaying CRLF multiline fences with LF-normalized body
//! - Finding #7: Manual save restore eligibility counts only saveable non-draft artifacts
use super::*;

use agents_auth::sessions::{ActorRef, Principal};
use agents_server::routes_prisms_billing::{prism_checks, prism_repair};

fn svg_tag(id: &str, body: &str) -> String {
    format!("<rantai-artifact id=\"{id}\" kind=\"svg\" title=\"SVG\">{body}</rantai-artifact>")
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

async fn seed_colliding_legacy_slugs(
    fx: &Fx,
    chat: Uuid,
    tag: &str,
) -> TestResult<(Uuid, Uuid, Uuid, String, String)> {
    let p_occ12 = fx
        .make_prism(&format!("{tag}-occ12"), "<h1>12</h1>")
        .await?;
    let p_occ16 = fx
        .make_prism(&format!("{tag}-occ16"), "<h1>16</h1>")
        .await?;
    let p_legacy = fx
        .make_prism(&format!("{tag}-legacy"), "<h1>L</h1>")
        .await?;
    let legacy_slug = format!("Chart:{tag}:{}:0", Uuid::now_v7().simple());
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let (cand12, cand16): (String, String) = sqlx::query_as(
        "SELECT 'chart-' || substr(md5($1::text || ':' || $2), 1, 12), \
                'chart-' || substr(md5($1::text || ':' || $2), 1, 16)",
    )
    .bind(chat)
    .bind(&legacy_slug)
    .fetch_one(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO chat_prism_bindings \
           (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
         VALUES ($1, $2, $3, $4, 'html', 1, $5, now()), \
                ($1, $2, $6, $7, 'html', 1, $8, now()), \
                ($1, $2, $9, $10, 'html', 1, $11, now())",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(&cand12)
    .bind(p_occ12)
    .bind(sha256_hex("<h1>12</h1>"))
    .bind(&cand16)
    .bind(p_occ16)
    .bind(sha256_hex("<h1>16</h1>"))
    .bind(&legacy_slug)
    .bind(p_legacy)
    .bind(sha256_hex("<h1>L</h1>"))
    .execute(tx.conn())
    .await?;
    sqlx::query(
        "INSERT INTO chat_prism_occurrences \
           (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
            outcome, actor_user_id) \
         VALUES ($1, $2, $3, 0, $4, $5, 1, $6, 'saved', $7)",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(Uuid::now_v7().to_string())
    .bind(&legacy_slug)
    .bind(p_legacy)
    .bind(sha256_hex("<h1>L</h1>"))
    .bind(fx.owner.as_uuid())
    .execute(tx.conn())
    .await?;
    tx.commit().await?;
    Ok((p_occ12, p_occ16, p_legacy, cand12, cand16))
}

#[tokio::test]
async fn db_migrate_upgrades_0061_and_0062_to_latest_without_collision_or_checksum_mismatch()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat_a = fx.chat(&fx.tok_owner, false).await?;
    let chat_b = fx.chat(&fx.tok_owner, false).await?;

    let _guard = MIGRATION_0062_LOCK.lock().await;
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;

    // Sequence A: DB at 0061 with occupied 12-char & 16-char candidates + legacy colon slug.
    let (p_occ12_a, p_occ16_a, p_legacy_a, cand12_a, cand16_a) =
        seed_colliding_legacy_slugs(&fx, chat_a, "R6b0061").await?;
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version >= 62")
        .execute(migrator.raw_pool())
        .await?;

    migrator.migrate().await?;

    let applied_a: Vec<i64> = sqlx::query_scalar(
        "SELECT version FROM _sqlx_migrations \
         WHERE version IN (62, 63) AND success = true ORDER BY version",
    )
    .fetch_all(migrator.raw_pool())
    .await?;
    assert_eq!(applied_a, vec![62, 63], "0061 -> latest must apply 62 & 63");

    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let binding_slug: String = sqlx::query_scalar(
            "SELECT slug FROM chat_prism_bindings \
             WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat_a)
        .bind(p_legacy_a)
        .fetch_one(tx.conn())
        .await?;
        let occ_slug: String = sqlx::query_scalar(
            "SELECT slug FROM chat_prism_occurrences \
             WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat_a)
        .bind(p_legacy_a)
        .fetch_one(tx.conn())
        .await?;
        let occ12_slug: String = sqlx::query_scalar(
            "SELECT slug FROM chat_prism_bindings \
             WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat_a)
        .bind(p_occ12_a)
        .fetch_one(tx.conn())
        .await?;
        let occ16_slug: String = sqlx::query_scalar(
            "SELECT slug FROM chat_prism_bindings \
             WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat_a)
        .bind(p_occ16_a)
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;

        assert_eq!(binding_slug, occ_slug);
        assert!(!binding_slug.contains(':'), "{binding_slug}");
        assert_ne!(binding_slug, cand12_a);
        assert_ne!(binding_slug, cand16_a);
        assert_eq!(occ12_slug, cand12_a);
        assert_eq!(occ16_slug, cand16_a);
    }

    // Sequence B: DB already at 0062 (with 0062's published checksum intact) upgrades to 0063.
    let (_p_occ12_b, _p_occ16_b, p_legacy_b, cand12_b, cand16_b) =
        seed_colliding_legacy_slugs(&fx, chat_b, "R6b0062").await?;
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 63")
        .execute(migrator.raw_pool())
        .await?;

    migrator.migrate().await?;

    let applied_b: Vec<i64> = sqlx::query_scalar(
        "SELECT version FROM _sqlx_migrations \
         WHERE version IN (62, 63) AND success = true ORDER BY version",
    )
    .fetch_all(migrator.raw_pool())
    .await?;
    assert_eq!(applied_b, vec![62, 63], "0062 -> latest must apply 63");

    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let binding_slug_b: String = sqlx::query_scalar(
        "SELECT slug FROM chat_prism_bindings \
         WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat_b)
    .bind(p_legacy_b)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert!(!binding_slug_b.contains(':'), "{binding_slug_b}");
    assert_ne!(binding_slug_b, cand12_b);
    assert_ne!(binding_slug_b, cand16_b);
    Ok(())
}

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
    let msg_id = Uuid::now_v7();
    let claimed_at = chrono::Utc::now();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
        sqlx::query(
            "INSERT INTO chat_messages (id, tenant_id, session_id, seq, role, content, status) \
             VALUES ($1, $2, $3, 1, 'assistant', '\"<svg/>\"'::jsonb, 'active')",
        )
        .bind(msg_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id, repair_status, repair_claimed_at) \
             VALUES ($1, $2, $3, 0, 'race-svg', $4, 1, $5, 'saved', $6, 'repairing', $7)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(msg_id.to_string())
        .bind(prism_id)
        .bind(sha256_hex(v1_svg))
        .bind(collab.as_uuid())
        .bind(claimed_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let race_barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&race_barrier);
    let b2 = Arc::clone(&race_barrier);
    let state_clone = fx.state.clone();
    let collab_principal = Principal::background(ActorRef::new(fx.tenant_a, collab));
    let msg_str = msg_id.to_string();
    let repaired_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"12\"/></svg>".to_owned();
    let repaired_svg_clone = repaired_svg.clone();
    let repair_task = async move {
        b1.wait().await;
        prism_repair::store_repaired_for_test(
            &state_clone,
            &collab_principal,
            collab_chat,
            msg_str,
            0,
            prism_id,
            1,
            "svg",
            "image.svg",
            &repaired_svg_clone,
            claimed_at,
        )
        .await
    };
    let app_race = fx.app.clone();
    let tok_race = fx.tok_owner.clone();
    let revoke_task = async move {
        b2.wait().await;
        call(
            &app_race,
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/grants/{collab}"),
            &tok_race,
            None,
        )
        .await
        .map(|resp| resp.status())
    };
    let (published, revoke_res) = tokio::join!(repair_task, revoke_task);
    let revoke_status = revoke_res?;
    assert_eq!(revoke_status, StatusCode::NO_CONTENT);

    let versions_after = fx.versions(prism_id).await?;
    if published {
        assert_eq!(versions_after.len(), 2);
    } else {
        assert_eq!(versions_after.len(), 1);
    }

    // After revocation has committed, `store_repaired` MUST ALWAYS refuse.
    let head_now = i32::try_from(versions_after.len()).unwrap_or(1);
    let retry_ok = prism_repair::store_repaired_for_test(
        &fx.state,
        &Principal::background(ActorRef::new(fx.tenant_a, collab)),
        collab_chat,
        msg_id.to_string(),
        0,
        prism_id,
        head_now,
        "svg",
        "image.svg",
        &repaired_svg,
        claimed_at,
    )
    .await;
    assert!(!retry_ok, "committed revocation must never be bypassed");
    assert_eq!(fx.versions(prism_id).await?.len(), versions_after.len());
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
