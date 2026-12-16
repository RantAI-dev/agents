//! Integration tests for Worker R4b fixes:
//! - Migration 0062 populated-DB upgrade under FORCE RLS (provenance + legacy colon slugs)
//! - Confirmed replacement of stale focused v1 while v2 is published
//! - Collaborator-authored stranded repair recovery past >10 ineligible rows
//! - Manual `keepIncomplete` save preserving observed physical head v2 without false conflict
//! - Stale repair worker `finish_failed` preserving winning `repaired` version status
use super::*;

use agents_auth::sessions::{ActorRef, Principal};
use agents_server::routes_prisms_billing::{prism_checks, prism_repair};

fn deck_json(heading: &str, aspect_ratio: &str) -> String {
    format!(
        "{{\"title\":\"Deck\",\"themeId\":\"default\",\"aspectRatio\":\"{aspect_ratio}\",\
         \"slides\":[{{\"slideNumber\":1,\"layoutKind\":\"bullets\",\"heading\":\"{heading}\",\
         \"bullets\":[\"One\"],\"speakerNotes\":null}}]}}"
    )
}

fn deck_tag(id: &str, body: &str) -> String {
    format!("<rantai-artifact id=\"{id}\" kind=\"deck\" title=\"Deck\">{body}</rantai-artifact>")
}

#[tokio::test]
async fn migration_0062_backfills_legacy_ai_and_slugs_under_force_rls_preserving_person_provenance()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;

    // Helper to create an HTML Prism via API (writes v1 with origin='person', saved_by_person=true).
    let make_html_prism = |title: &str, body: &str| {
        let title = title.to_owned();
        let body = body.to_owned();
        let fx_ref = &fx;
        async move {
            let (status, created) = fx_ref
                .call(
                    Method::POST,
                    "/v1/prisms",
                    &fx_ref.tok_owner,
                    Some(json!({
                        "kind": "html",
                        "title": title,
                        "entryFile": "index.html",
                        "bodyContent": body,
                        "files": [{
                            "path": "index.html",
                            "contentType": "text/html",
                            "sizeBytes": body.len(),
                            "sha256Hex": sha256_hex(&body),
                        }]
                    })),
                )
                .await?;
            assert_eq!(status, StatusCode::OK, "{created}");
            let id: Uuid =
                serde_json::from_value(created.get("id").cloned().ok_or("prism id missing")?)?;
            Ok::<Uuid, Box<dyn std::error::Error>>(id)
        }
    };

    // (a) Legacy AI HTML: origin='person', saved_by_person=false, validation_status='unchecked',
    //     with a saved chat_prism_occurrences row and a legacy colon-containing slug.
    let legacy_ai_prism = make_html_prism("Legacy AI HTML", "<h1>AI</h1>").await?;
    // (b) Pre-0055 manual HTML: origin='person', saved_by_person=false, validation_status='unchecked',
    //     NO chat_prism_occurrences row.
    let pre0055_manual_prism = make_html_prism("Pre-0055 Manual", "<h1>OLD_MANUAL</h1>").await?;
    // (c) Equal-body manual HTML: origin='person', saved_by_person=true, validation_status='unchecked',
    //     AND a saved chat_prism_occurrences row pointing to it!
    let equal_body_manual_prism =
        make_html_prism("Equal Body Manual", "<h1>PERSON_OWNED</h1>").await?;

    let legacy_slug = format!("Chart:Legacy:{}:0", Uuid::now_v7().simple());
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        for prism_id in [legacy_ai_prism, pre0055_manual_prism] {
            sqlx::query(
                "UPDATE prism_versions \
                 SET origin = 'person', saved_by_person = false, validation_status = 'unchecked' \
                 WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        }
        sqlx::query(
            "UPDATE prism_versions \
             SET origin = 'person', saved_by_person = true, validation_status = 'unchecked' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(equal_body_manual_prism)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_bindings \
               (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
             VALUES ($1, $2, $3, $4, 'html', 1, $5, now())",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(&legacy_slug)
        .bind(legacy_ai_prism)
        .bind(sha256_hex("<h1>AI</h1>"))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id) \
             VALUES ($1, $2, $3, 0, $4, $5, 1, $6, 'saved', NULL), \
                    ($1, $2, $7, 0, 'manual-eq', $8, 1, $9, 'saved', NULL)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(Uuid::now_v7().to_string())
        .bind(&legacy_slug)
        .bind(legacy_ai_prism)
        .bind(sha256_hex("<h1>AI</h1>"))
        .bind(Uuid::now_v7().to_string())
        .bind(equal_body_manual_prism)
        .bind(sha256_hex("<h1>PERSON_OWNED</h1>"))
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Execute the exact 0062 migration SQL as `rantai_migrator` with NO tenant GUC set!
    let _migration_guard = MIGRATION_0062_LOCK.lock().await;
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;
    let sql_0062 =
        include_str!("../../../../agents-db/migrations/0062_prism_backfill_rls_and_provenance.sql");
    sqlx::raw_sql(sql_0062).execute(migrator.raw_pool()).await?;
    drop(_migration_guard);

    // Verify all 3 provenance cases + normalized legacy slug + actor_user_id backfill.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let row_a: (String, Option<String>, Option<i32>) = sqlx::query_as(
            "SELECT v.origin, v.validation_status, prism_current_version(v.tenant_id, v.prism_id) \
             FROM prism_versions v WHERE v.tenant_id = $1 AND v.prism_id = $2 AND v.version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(legacy_ai_prism)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(
            row_a.0, "ai",
            "legacy AI version must be marked origin='ai'"
        );
        assert_eq!(
            row_a.1.as_deref(),
            Some("pending"),
            "legacy AI HTML must be queued as pending"
        );
        assert_eq!(
            row_a.2, None,
            "pending legacy AI HTML must stay unpublished until checked"
        );

        let row_b: (String, Option<String>, Option<i32>) = sqlx::query_as(
            "SELECT v.origin, v.validation_status, prism_current_version(v.tenant_id, v.prism_id) \
             FROM prism_versions v WHERE v.tenant_id = $1 AND v.prism_id = $2 AND v.version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(pre0055_manual_prism)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(
            row_b.0, "person",
            "pre-0055 manual version without occurrence must stay origin='person'"
        );
        assert_eq!(row_b.1.as_deref(), Some("unchecked"));
        assert_eq!(row_b.2, Some(1));

        let row_c: (String, Option<String>, Option<i32>) = sqlx::query_as(
            "SELECT v.origin, v.validation_status, prism_current_version(v.tenant_id, v.prism_id) \
             FROM prism_versions v WHERE v.tenant_id = $1 AND v.prism_id = $2 AND v.version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(equal_body_manual_prism)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(
            row_c.0, "person",
            "equal-body saved_by_person=true version must stay origin='person'"
        );
        assert_eq!(row_c.1.as_deref(), Some("unchecked"));
        assert_eq!(row_c.2, Some(1));

        let binding_slug: String = sqlx::query_scalar(
            "SELECT slug FROM chat_prism_bindings \
             WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(legacy_ai_prism)
        .fetch_one(tx.conn())
        .await?;
        let (occ_slug, occ_actor): (String, Option<Uuid>) = sqlx::query_as(
            "SELECT slug, actor_user_id FROM chat_prism_occurrences \
             WHERE tenant_id = $1 AND chat_id = $2 AND prism_id = $3",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(legacy_ai_prism)
        .fetch_one(tx.conn())
        .await?;
        assert_eq!(
            binding_slug, occ_slug,
            "binding and occurrence slugs must stay aligned"
        );
        assert!(
            !binding_slug.contains(':'),
            "colon must be normalized away: {binding_slug}"
        );
        assert!(binding_slug.len() <= 64, "slug too long: {binding_slug}");
        assert_eq!(
            agents_sandbox::artifact_tags::slugify(&binding_slug),
            binding_slug,
            "normalized slug must be slugify-invariant: {binding_slug}"
        );
        assert_eq!(
            occ_actor,
            Some(fx.owner.as_uuid()),
            "actor_user_id must be backfilled from chat_sessions.user_id"
        );
        tx.commit().await?;
    }

    // Verify RLS is STILL enabled and FORCED on all 5 tables.
    for table in [
        "prism_versions",
        "prisms",
        "chat_prism_occurrences",
        "chat_prism_bindings",
        "chat_sessions",
    ] {
        let (rls_enabled, rls_forced): (bool, bool) = sqlx::query_as(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_class WHERE relname = $1",
        )
        .bind(table)
        .fetch_one(migrator.raw_pool())
        .await?;
        assert!(rls_enabled, "{table} must have RLS enabled after 0062");
        assert!(rls_forced, "{table} must have FORCE RLS after 0062");
    }
    Ok(())
}

#[tokio::test]
async fn confirmed_replace_of_stale_focused_v1_writes_v3_and_rejects_concurrent_v3() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&Fx::svg_tag("doc", "V1BODY"))?;
    fx.turn(
        chat,
        json!({ "content": "make doc", "prismIntent": { "create": { "kind": "svg" } } }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let prism_id: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id")?,
    )?;
    // Advance to published v2 via Studio.
    let (status, v2) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            &fx.tok_owner,
            Some(json!({
                "bodyContent": "<svg><text>V2BODY</text></svg>",
                "expectedBaseVersion": 1
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{v2}");

    // Focus older v1 -> turn records a conflict (version=2, baseVersion=1).
    fx.stub.enqueue(&Fx::svg_tag("doc", "FROMV1_REPLACE"))?;
    fx.turn(
        chat,
        json!({
            "content": "update v1",
            "focusPrism": { "prismId": prism_id, "version": 1 }
        }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let conflict_occ = reg.pointer("/occurrences/1").ok_or("conflict occurrence")?;
    assert_eq!(
        conflict_occ.get("outcome").and_then(Value::as_str),
        Some("conflict"),
        "{conflict_occ}"
    );
    let conflict_msg_id: Uuid = serde_json::from_value(
        conflict_occ
            .get("messageId")
            .cloned()
            .ok_or("conflict messageId")?,
    )?;

    // Confirm replacement of v2 (`replaceNewer=true, expectedVersion=2`): must succeed and create v3!
    let (status, saved) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": conflict_msg_id,
                "ordinal": 0,
                "replaceNewer": true,
                "expectedVersion": 2
            })),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "confirmed replacement of stale focused v1 must not loop on 409: {saved}"
    );
    assert_eq!(saved.get("latestVersion").and_then(Value::as_i64), Some(3));
    assert_eq!(fx.versions(prism_id).await?.len(), 3);

    // Now test concurrent move: focus v1 again -> conflict at version=3, then Studio writes v4.
    fx.stub
        .enqueue(&Fx::svg_tag("doc", "FROMV1_STALE_CONFIRM"))?;
    fx.turn(
        chat,
        json!({
            "content": "update v1 again",
            "focusPrism": { "prismId": prism_id, "version": 1 }
        }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let conflict_occ_2 = reg
        .pointer("/occurrences/2")
        .ok_or("conflict occurrence 2")?;
    let conflict_msg_id_2: Uuid = serde_json::from_value(
        conflict_occ_2
            .get("messageId")
            .cloned()
            .ok_or("conflict messageId 2")?,
    )?;
    let (status, v4) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            &fx.tok_owner,
            Some(json!({
                "bodyContent": "<svg><text>V4BODY</text></svg>",
                "expectedBaseVersion": 3
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{v4}");

    // Confirming with stale expectedVersion=3 must still conflict (409, latestVersion=4)!
    let (status, conflict_res) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": conflict_msg_id_2,
                "ordinal": 0,
                "replaceNewer": true,
                "expectedVersion": 3
            })),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict_res}");
    assert_eq!(fx.versions(prism_id).await?.len(), 4);
    Ok(())
}

#[tokio::test]
async fn worker_recovers_collaborator_stranded_repair_past_ten_ineligible_rows() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fx.state.prism_check_gate = Some(Arc::clone(&gate));
    fx.rebuild();

    // Provision a non-admin collaborator in tenant_a.
    let migrator_url = std::env::var("MIGRATOR_DATABASE_URL")?;
    let migrator = DbPool::connect(&migrator_url, 4).await?;
    let collab = UserId::new();
    sqlx::query("INSERT INTO users (id, email, display_name) VALUES ($1, $2, 'CollabRepair')")
        .bind(collab.as_uuid())
        .bind(format!(
            "{}-collab-repair@prism-turn.local",
            collab.as_uuid().simple()
        ))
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
        .bind(format!("member-rep-{}", collab.as_uuid().simple()))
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

    // Seed 12 ineligible stranded rows (incognito chats, older validation_checked_at) ahead of the
    // collaborator's eligible stranded repair so LIMIT 10 would have starved it.
    let incog_chat = fx.chat(&fx.tok_owner, true).await?;
    for i in 0..12_i32 {
        let p_id = Uuid::now_v7();
        let m_id = Uuid::now_v7();
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'svg', $4, 1, now() - interval '1 hour', now() - interval '1 hour')",
        )
        .bind(p_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(fx.owner.as_uuid())
        .bind(format!("Ineligible {i}"))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, entry_file, created_at, origin, validation_status, \
                validation_diagnostics, validation_checked_at) \
             VALUES ($1, $2, $3, 1, 'k', $4, '<svg><rect></svg>', 'image.svg', \
                     now() - interval '1 hour', 'ai', 'invalid', '[\"bad\"]', \
                     now() - interval '30 minutes' + make_interval(secs => $5))",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(p_id)
        .bind(sha256_hex("<svg><rect></svg>"))
        .bind(f64::from(i))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, finish_outcome) \
             VALUES ($1, $2, $3, $4, 'assistant', to_jsonb('bad'::text), 'active', 'completed')",
        )
        .bind(m_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(incog_chat)
        .bind(i64::from(i) + 1)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id) \
             VALUES ($1, $2, $3, 0, $4, $5, 1, $6, 'saved', $7)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(incog_chat)
        .bind(m_id.to_string())
        .bind(format!("incog-{i}"))
        .bind(p_id)
        .bind(sha256_hex("<svg><rect></svg>"))
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Owner creates a valid SVG Prism and grants collaborator `edit` access.
    let valid_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let (status, created) = fx
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "svg",
                "title": "Collab Owned Edit",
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
    let (status, grant) = fx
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
    assert_eq!(status, StatusCode::OK, "{grant}");

    // Collaborator creates a chat and saves an invalid AI v2 (stranded after validation).
    let collab_chat = fx.chat(&tok_collab, false).await?;
    let bad_svg = "<svg><rect></svg>";
    let collab_msg = Uuid::now_v7();
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
        sqlx::query(
            "INSERT INTO chat_messages \
               (id, tenant_id, session_id, seq, role, content, status, finish_outcome) \
             VALUES ($1, $2, $3, 1, 'assistant', to_jsonb($4::text), 'active', 'completed')",
        )
        .bind(collab_msg)
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(format!(
            "<rantai-artifact id=\"icon\" kind=\"svg\" title=\"Icon\">{bad_svg}</rantai-artifact>"
        ))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, entry_file, created_at, model, origin, validation_status, \
                validation_diagnostics, validation_checked_at) \
             VALUES ($1, $2, $3, 2, 'k2', $4, $5, 'image.svg', now() - interval '2 minutes', \
                     'prime', 'ai', 'invalid', '[\"unclosed element <rect>\"]', \
                     now() - interval '10 seconds')",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(sha256_hex(bad_svg))
        .bind(bad_svg)
        .execute(tx.conn())
        .await?;
        sqlx::query("UPDATE prisms SET latest_version = 2 WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        sqlx::query(
            "INSERT INTO chat_prism_bindings \
               (tenant_id, chat_id, slug, prism_id, kind, latest_version, latest_sha256, updated_at) \
             VALUES ($1, $2, 'icon', $3, 'svg', 2, $4, now())",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(prism_id)
        .bind(sha256_hex(bad_svg))
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, actor_user_id) \
             VALUES ($1, $2, $3, 0, 'icon', $4, 2, $5, 'saved', $6)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(collab_chat)
        .bind(collab_msg.to_string())
        .bind(prism_id)
        .bind(sha256_hex(bad_svg))
        .bind(collab.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Release gate and run worker once: must paginate past the 12 ineligible rows and repair
    // the collaborator's v2 -> v3!
    fx.stub
        .enqueue("<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"8\"/></svg>")?;
    fx.state.prism_check_gate = None;
    let recovered = prism_checks::run_next_prism_check(&fx.state, Some(fx.tenant_a))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(
        recovered,
        "worker must recover collaborator stranded repair past >10 ineligible rows"
    );

    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(collab)).await?;
        let (occ_ver, occ_repair, repaired_from): (i32, Option<String>, Option<i32>) =
            sqlx::query_as(
                "SELECT version, repair_status, repaired_from_version \
                 FROM chat_prism_occurrences \
                 WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = 0",
            )
            .bind(fx.tenant_a.as_uuid())
            .bind(collab_chat)
            .bind(collab_msg.to_string())
            .fetch_one(tx.conn())
            .await?;
        tx.commit().await?;
        assert_eq!(occ_ver, 3, "repaired version must be v3");
        assert_eq!(occ_repair.as_deref(), Some("repaired"));
        assert_eq!(
            repaired_from,
            Some(2),
            "repaired_from_version must record exact predecessor v2"
        );
    }
    Ok(())
}

#[tokio::test]
async fn manual_keep_incomplete_save_uses_observed_physical_head_v2_without_false_conflict()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let v1 = deck_json("V1_PUBLISHED", "16:9");
    fx.stub.enqueue(&deck_tag("deck", &v1))?;
    fx.turn(
        chat,
        json!({ "content": "make deck", "prismIntent": { "create": { "kind": "deck" } } }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let prism_id: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id")?,
    )?;

    // Ensure v1 is published ('ok') and seed an invalid physical head v2 (so published=1, head=2).
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_versions SET validation_status = 'ok' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, entry_file, created_at, origin, validation_status, \
                validation_diagnostics, validation_checked_at) \
             VALUES ($1, $2, $3, 2, 'k-bad', $4, '{bad json', 'deck.json', now(), 'ai', \
                     'invalid', '[\"invalid json\"]', now())",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(sha256_hex("{bad json"))
        .execute(tx.conn())
        .await?;
        sqlx::query("UPDATE prisms SET latest_version = 2 WHERE tenant_id = $1 AND id = $2")
            .bind(fx.tenant_a.as_uuid())
            .bind(prism_id)
            .execute(tx.conn())
            .await?;
        tx.commit().await?;
    }

    // Run a truncated turn focusing published v1 while physical head is invalid v2.
    let v3_body = deck_json("V3_FROM_TRUNCATED", "16:9");
    fx.stub.enqueue_raw(&sse_deltas(
        &[json!({ "content": deck_tag("deck", &v3_body) })],
        Some("length"),
    ))?;
    let (status, text) = fx
        .post_message(
            &fx.tok_owner,
            chat,
            json!({
                "content": "rewrite deck",
                "focusPrism": { "prismId": prism_id, "version": 1 }
            }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("event: truncated"), "{text}");

    // Find the truncated assistant message id.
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

    // Manual `keepIncomplete: true` save must reuse the stored observed physical head (v2) and
    // succeed with 200 OK (v3), NOT false-conflict against unchanged v2!
    let (status, saved) = fx
        .call(
            Method::POST,
            &format!("/v1/chats/{chat}/prisms/save"),
            &fx.tok_owner,
            Some(json!({
                "messageId": truncated_msg,
                "ordinal": 0,
                "keepIncomplete": true
            })),
        )
        .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "keepIncomplete save must not false-conflict against unchanged invalid physical head v2: {saved}"
    );
    assert_eq!(saved.get("latestVersion").and_then(Value::as_i64), Some(3));
    assert_eq!(fx.versions(prism_id).await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn stale_repair_worker_finish_failed_preserves_repaired_version_status() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let bad_svg = "<svg><rect></svg>";
    let good_svg =
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>";
    let prism_id = Uuid::now_v7();
    let msg_id = Uuid::now_v7();
    let stale_claimed_at = chrono::Utc::now() - chrono::TimeDelta::minutes(20);
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO prisms \
               (id, tenant_id, owner_user_id, kind, title, latest_version, created_at, updated_at) \
             VALUES ($1, $2, $3, 'svg', 'Race Prism', 2, now(), now())",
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
        sqlx::query(
            "INSERT INTO chat_prism_occurrences \
               (tenant_id, chat_id, message_id, ordinal, slug, prism_id, version, content_sha256, \
                outcome, repair_status, repair_claimed_at, repaired_from_version, actor_user_id) \
             VALUES ($1, $2, $3, 0, 'race', $4, 2, $5, 'saved', 'repaired', now(), 1, $6)",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(chat)
        .bind(msg_id.to_string())
        .bind(prism_id)
        .bind(sha256_hex(good_svg))
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Stale worker calls `finish_failed` with its old `claimed_at` timestamp after reclaiming
    // worker already committed `repair_status = 'repaired'`.
    let principal = Principal::background(ActorRef::new(fx.tenant_a, fx.owner));
    prism_repair::finish_failed_for_test(
        &fx.state,
        &principal,
        chat,
        msg_id.to_string(),
        0,
        prism_id,
        1,
        stale_claimed_at,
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
    let occ_repair: Option<String> = sqlx::query_scalar(
        "SELECT repair_status FROM chat_prism_occurrences \
         WHERE tenant_id = $1 AND chat_id = $2 AND message_id = $3 AND ordinal = 0",
    )
    .bind(fx.tenant_a.as_uuid())
    .bind(chat)
    .bind(msg_id.to_string())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;

    assert_eq!(
        v1_repair.as_deref(),
        Some("repaired"),
        "stale finish_failed must NOT overwrite prism_versions.repair_status='repaired'"
    );
    assert_eq!(occ_repair.as_deref(), Some("repaired"));
    Ok(())
}
