//! Integration tests for Worker R5b fixes (Astra Round 4 re-review findings):
//! - Finding #1: Revoked collaborator cannot publish an in-flight repair
//! - Finding #2: Manual `replaceNewer=true` with `expectedVersion` enforces locked head even
//!   without a recorded conflict occurrence
//! - Finding #3: Restore intent for Prism A does not suppress stale-source conflict for Prism B
//! - Finding #5: Migration 0062 resolves legacy slug collisions when both 12-char and 16-char
//!   hash candidates are already occupied
//! - Finding #6: Stranded repair keyset pagination finds the 26th tied occurrence on the same
//!   invalid version
//! - Finding #7: Losing repair worker's `finish_failed` on a second occurrence does not overwrite
//!   `prism_versions.repair_status = 'repaired'`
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

#[tokio::test]
async fn revoked_collaborator_cannot_publish_in_flight_repair() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let (collab, tok_collab) = create_collaborator(&fx, "r5b-revoke").await?;
    let v1_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let prism_id = make_svg_prism(&fx, "Revocable SVG", v1_svg).await?;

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

    // Wait until the post-commit repair has claimed the occurrence and entered the LLM call.
    fx.stub.wait_captured(2).await?;

    // Revoke collaborator edit access while the repair LLM response is in-flight!
    let (status, revoke_val) = fx
        .call(
            Method::DELETE,
            &format!("/v1/prisms/{prism_id}/grants/{collab}"),
            &fx.tok_owner,
            None,
        )
        .await?;
    assert!(status.is_success(), "{status} {revoke_val}");

    // Release the valid repair reply. `store_repaired` must recheck `prism.edit`, abort without
    // inserting v3, and cleanly fail the repair claim.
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
        "revoked collaborator repair claim must be cleanly failed, not stuck or repaired"
    );

    let versions = fx.versions(prism_id).await?;
    assert_eq!(
        versions.len(),
        2,
        "revoked collaborator must NOT publish repaired v3: {versions:?}"
    );
    Ok(())
}

#[tokio::test]
async fn manual_replace_newer_enforces_expected_version_without_conflict_occurrence() -> TestResult
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let v1_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let v2_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"20\" height=\"20\"/></svg>";
    let v3_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"30\" height=\"30\"/></svg>";
    let answer_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"9\"/></svg>";

    fx.stub.enqueue(&svg_tag("card", v1_svg))?;
    fx.turn(
        chat,
        json!({
            "content": "create card svg",
            "prismIntent": { "create": { "kind": "svg" } }
        }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let prism_id: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id missing")?,
    )?;

    // Turn 2 (truncated while Prism is still at v1): no occurrence is created yet, and the user
    // turn's stored `request_context` records `prism_id` at v1.
    fx.stub.enqueue_raw(&sse_deltas(
        &[json!({ "content": svg_tag("card", answer_svg) })],
        Some("length"),
    ))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "tweak the card svg",
                "prismRefs": [{ "prismId": prism_id, "version": 1 }]
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");

    let unsaved_msg: Uuid = {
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

    // Studio advances Prism to v2 while the truncated answer is still unsaved.
    studio_svg_version(&fx, prism_id, v2_svg, 2).await?;

    // 1. Initial manual save conflicts against v2 (no conflict occurrence is created).
    let (status, conflict1) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": unsaved_msg,
                "ordinal": 0,
                "keepIncomplete": true
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict1}");
    assert_eq!(
        conflict1
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(2),
        "{conflict1}"
    );

    // 2. Studio advances Prism to v3 before the caller confirms replacement of v2.
    studio_svg_version(&fx, prism_id, v3_svg, 3).await?;

    // 3. Resubmitting `replaceNewer=true, expectedVersion=2` MUST conflict with actual head 3!
    let (status, conflict2) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": unsaved_msg,
                "ordinal": 0,
                "keepIncomplete": true,
                "replaceNewer": true,
                "expectedVersion": 2
            })),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "stale expectedVersion=2 must not overwrite unconfirmed head v3: {conflict2}"
    );
    assert_eq!(
        conflict2
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(3),
        "{conflict2}"
    );
    assert_eq!(
        fx.versions(prism_id).await?.len(),
        3,
        "v3 must remain the latest version after rejected stale replacement"
    );

    // 4. Positive control: confirming `expectedVersion=3` succeeds and writes v4.
    let (status, saved) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": unsaved_msg,
                "ordinal": 0,
                "keepIncomplete": true,
                "replaceNewer": true,
                "expectedVersion": 3
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved.get("latestVersion").and_then(Value::as_i64), Some(4));
    assert_eq!(fx.versions(prism_id).await?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn restore_intent_for_prism_a_does_not_suppress_stale_conflict_for_prism_b() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let a_v1 = "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"11\" height=\"11\"/></svg>";
    let a_v2 = "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"22\" height=\"22\"/></svg>";
    let b_v1 = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"11\"/></svg>";
    let b_v2 = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"22\"/></svg>";

    // Create Prism A and Prism B via chat turns (both same kind `svg` to prove scoping is by ID),
    // then advance both in Studio so v2 is the published & physical head for both.
    fx.stub.enqueue(&svg_tag("prism-a", a_v1))?;
    fx.turn(
        chat,
        json!({
            "content": "create prism A",
            "prismIntent": { "create": { "kind": "svg" } }
        }),
    )
    .await?;
    fx.stub.enqueue(&svg_tag("prism-b", b_v1))?;
    fx.turn(
        chat,
        json!({
            "content": "create prism B",
            "prismIntent": { "create": { "kind": "svg" } }
        }),
    )
    .await?;

    let reg = fx.registry(chat).await?;
    let bindings = reg
        .get("bindings")
        .and_then(Value::as_array)
        .ok_or("bindings missing")?;
    let prism_a: Uuid = serde_json::from_value(
        bindings
            .iter()
            .find(|b| b.get("slug").and_then(Value::as_str) == Some("prism-a"))
            .and_then(|b| b.get("prismId"))
            .cloned()
            .ok_or("prism A binding missing")?,
    )?;
    let prism_b: Uuid = serde_json::from_value(
        bindings
            .iter()
            .find(|b| b.get("slug").and_then(Value::as_str) == Some("prism-b"))
            .and_then(|b| b.get("prismId"))
            .cloned()
            .ok_or("prism B binding missing")?,
    )?;

    studio_svg_version(&fx, prism_a, a_v2, 2).await?;
    studio_svg_version(&fx, prism_b, b_v2, 2).await?;

    // Turn 1: Request restore of Prism A (v1) while attaching Prism B at stale v1.
    // Truncated answer emits Prism B's bound tag.
    let b_truncated_body = "<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"77\"/></svg>";
    fx.stub.enqueue_raw(&sse_deltas(
        &[json!({ "content": svg_tag("prism-b", b_truncated_body) })],
        Some("length"),
    ))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "restore A while referencing B",
                "prismIntent": { "edit": { "prismId": prism_a, "version": 1, "restore": true } },
                "prismRefs": [{ "prismId": prism_b, "version": 1 }]
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");

    let truncated_b_msg: Uuid = {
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

    // Manual `keepIncomplete: true` on Prism B's tag MUST still conflict (409) because restore
    // intent was scoped to Prism A, NOT Prism B!
    let (status, conflict_b) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": truncated_b_msg,
                "ordinal": 0,
                "keepIncomplete": true
            })),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "restore intent for Prism A must NOT suppress stale-published conflict for Prism B: {conflict_b}"
    );
    assert_eq!(
        conflict_b
            .pointer("/error/details/latestVersion")
            .and_then(Value::as_i64),
        Some(2),
        "{conflict_b}"
    );
    assert_eq!(
        fx.versions(prism_b).await?.len(),
        2,
        "Prism B must remain at v2"
    );

    // Positive control: A truncated answer containing Prism A's bound tag under the same restore
    // intent for Prism A DOES succeed with `keepIncomplete: true` and advances Prism A to v3.
    let a_truncated_body =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"77\" height=\"77\"/></svg>";
    fx.stub.enqueue_raw(&sse_deltas(
        &[json!({ "content": svg_tag("prism-a", a_truncated_body) })],
        Some("length"),
    ))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "restore A now",
                "prismIntent": { "edit": { "prismId": prism_a, "version": 1, "restore": true } }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");
    let truncated_a_msg: Uuid = {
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
    let (status, saved_a) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": truncated_a_msg,
                "ordinal": 0,
                "keepIncomplete": true
            })),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "restore intent for Prism A should still allow manual keep on Prism A: {saved_a}"
    );
    assert_eq!(
        saved_a.get("latestVersion").and_then(Value::as_i64),
        Some(3)
    );
    Ok(())
}

#[tokio::test]
async fn migration_0063_handles_occupied_12_and_16_char_slug_candidates() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let p_occ12 = fx.make_prism("Occupied 12", "<h1>12</h1>").await?;
    let p_occ16 = fx.make_prism("Occupied 16", "<h1>16</h1>").await?;
    let p_legacy = fx.make_prism("Legacy Colliding", "<h1>L</h1>").await?;

    let legacy_slug = format!("Chart:Collide:{}:0", Uuid::now_v7().simple());
    let (cand12, cand16): (String, String) = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let (h12, h16): (String, String) = sqlx::query_as(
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
        .bind(&h12)
        .bind(p_occ12)
        .bind(sha256_hex("<h1>12</h1>"))
        .bind(&h16)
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
        (h12, h16)
    };

    // Execute 0063 as `rantai_migrator` with NO tenant GUC set; must NOT fail with PK violation!
    let _migration_guard = MIGRATION_0062_LOCK.lock().await;
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;
    let sql_0063 =
        include_str!("../../../../agents-db/migrations/0063_prism_legacy_slug_unique_backfill.sql");
    sqlx::raw_sql(sql_0063).execute(migrator.raw_pool()).await?;
    drop(_migration_guard);

    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let binding_slug: String = sqlx::query_scalar(
        "SELECT slug FROM chat_prism_bindings \
         WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(p_legacy)
    .fetch_one(tx.conn())
    .await?;
    let occ_slug: String = sqlx::query_scalar(
        "SELECT slug FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(p_legacy)
    .fetch_one(tx.conn())
    .await?;
    let occ12_prism: Uuid = sqlx::query_scalar(
        "SELECT prism_id FROM chat_prism_bindings \
         WHERE tenant_id = $1 AND chat_id = $2 AND slug = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(&cand12)
    .fetch_one(tx.conn())
    .await?;
    let occ16_prism: Uuid = sqlx::query_scalar(
        "SELECT prism_id FROM chat_prism_bindings \
         WHERE tenant_id = $1 AND chat_id = $2 AND slug = $3",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(&cand16)
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;

    assert_eq!(binding_slug, occ_slug, "binding and occurrence must match");
    assert_ne!(
        binding_slug, cand12,
        "must not overwrite occupied 12-char slug"
    );
    assert_ne!(
        binding_slug, cand16,
        "must not overwrite occupied 16-char slug"
    );
    assert!(
        !binding_slug.contains(':'),
        "colon must be removed: {binding_slug}"
    );
    assert!(binding_slug.len() <= 64, "slug too long: {binding_slug}");
    assert!(
        binding_slug
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-'),
        "slug must match ^[a-z0-9-]+$: {binding_slug}"
    );
    assert_eq!(occ12_prism, p_occ12);
    assert_eq!(occ16_prism, p_occ16);
    Ok(())
}

#[tokio::test]
async fn stranded_repair_pagination_finds_26th_tied_occurrence_on_same_version() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let bad_svg = "<svg><rect></svg>";
    let good_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"14\" height=\"14\"/></svg>";
    let prism_id = Uuid::now_v7();
    let msg_id = Uuid::now_v7();
    let draft_ordinals: Vec<i32> = (0..25_i32).collect();

    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'svg', 'Tied 26 Prism', 1, now(), now())",
        )
        .bind(prism_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, entry_file, created_at, model, origin, validation_status, \
                validation_diagnostics, validation_checked_at) \
             VALUES ($1, $2, $3, 1, 'k1', $4, $5, 'image.svg', now() - interval '2 minutes', \
                     'stub-model', 'ai', 'invalid', '[\"unclosed <rect>\"]', \
                     now() - interval '1 minute')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(sha256_hex(bad_svg))
        .bind(bad_svg)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO resource_grants \
               (id, tenant_id, resource_kind, resource_id, principal_kind, principal_id, access_level) \
             VALUES ($1, $2, 'prism', $3, 'user', $4, 'admin')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, finish_outcome, \
                prism_draft_ordinals) \
             VALUES ($1, $2, $3, 1, 'assistant', to_jsonb('tied'::text), 'active', 'completed', $4)",
        )
        .bind(msg_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(&draft_ordinals)
        .execute(tx.conn())
        .await?;
        // Seed 26 occurrences all referencing the EXACT same (validation_checked_at, prism_id,
        // version): ordinals 0..24 are ineligible (in prism_draft_ordinals), ordinal 25 is eligible!
        for ordinal in 0..26_i32 {
            sqlx::query(
                "INSERT INTO chat_prism_occurrences \
                   (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, \
                    content_sha256, outcome, actor_user_id) \
                 VALUES ($1, $2, $3, $4, $5, $6, 1, $7, 'saved', $8)",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(chat)
            .bind(msg_id.to_string())
            .bind(ordinal)
            .bind(format!("tied-{ordinal}"))
            .bind(prism_id)
            .bind(sha256_hex(bad_svg))
            .bind(fx.owner.as_uuid())
            .execute(tx.conn())
            .await?;
        }
        tx.commit().await?;
    }

    fx.stub.enqueue(good_svg)?;
    let ran = prism_checks::run_next_prism_check(&fx.state, Some(fx.tenant_a))
        .await
        .map_err(|err| format!("run_next_prism_check failed: {err:?}"))?;
    assert!(
        ran,
        "stranded repair pagination must reach the 26th tied occurrence on page 2"
    );

    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let occ25: (i32, Option<String>) = sqlx::query_as(
        "SELECT version, repair_status FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = 25",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(msg_id.to_string())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;

    assert_eq!(occ25.0, 2, "26th tied occurrence must be repaired to v2");
    assert_eq!(occ25.1.as_deref(), Some("repaired"));
    assert_eq!(fx.versions(prism_id).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn losing_repair_on_second_occurrence_does_not_overwrite_repaired_version_status()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat_a = fx.chat(&fx.tok_owner, false).await?;
    let chat_b = fx.chat(&fx.tok_owner, false).await?;
    let bad_svg = "<svg><rect></svg>";
    let good_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"16\" height=\"16\"/></svg>";
    let prism_id = Uuid::now_v7();
    let msg_a = Uuid::now_v7();
    let msg_b = Uuid::now_v7();
    let worker_b_claimed_at = chrono::Utc::now();

    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'svg', 'Two-Occ Prism', 2, now(), now())",
        )
        .bind(prism_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, entry_file, created_at, origin, validation_status, repair_status) \
             VALUES ($1, $2, $3, 1, 'k1', $4, $5, 'image.svg', now(), 'ai', 'invalid', 'repaired'), \
                    ($6, $2, $3, 2, 'k2', $7, $8, 'image.svg', now(), 'ai', 'ok', 'repaired')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(sha256_hex(bad_svg))
        .bind(bad_svg)
        .bind(Uuid::now_v7())
        .bind(sha256_hex(good_svg))
        .bind(good_svg)
        .execute(tx.conn())
        .await?;
        // Worker A already repaired Occurrence 1 (chat_a -> v2, 'repaired').
        // Worker B still holds a valid active claim on Occurrence 2 (chat_b -> v1, 'repairing').
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, repair_status, repair_claimed_at, repaired_from_version, actor_user_id) \
             VALUES ($1, $2, $3, 0, 'occ-a', $4, 2, $5, 'saved', 'repaired', now(), 1, $6), \
                    ($1, $7, $8, 0, 'occ-b', $4, 1, $9, 'saved', 'repairing', $10, NULL, $6)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat_a)
        .bind(msg_a.to_string())
        .bind(prism_id)
        .bind(sha256_hex(good_svg))
        .bind(fx.owner.as_uuid())
        .bind(chat_b)
        .bind(msg_b.to_string())
        .bind(sha256_hex(bad_svg))
        .bind(worker_b_claimed_at)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Worker B loses the race and calls `finish_failed` with its matching `claimed_at`.
    let principal = Principal::background(ActorRef::new(fx.tenant_a, fx.owner));
    prism_repair::finish_failed_for_test(
        &fx.state,
        &principal,
        chat_b,
        msg_b.to_string(),
        0,
        prism_id,
        1,
        worker_b_claimed_at,
    )
    .await;

    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let v1_repair: Option<String> = sqlx::query_scalar(
        "SELECT repair_status FROM prism_versions \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(prism_id)
    .fetch_one(tx.conn())
    .await?;
    let occ_b_repair: Option<String> = sqlx::query_scalar(
        "SELECT repair_status FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = 0",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat_b)
    .bind(msg_b.to_string())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;

    assert_eq!(
        occ_b_repair.as_deref(),
        Some("failed"),
        "losing occurrence should transition to failed"
    );
    assert_eq!(
        v1_repair.as_deref(),
        Some("repaired"),
        "losing finish_failed on another occurrence must NOT overwrite prism_versions.repair_status='repaired'"
    );
    Ok(())
}
