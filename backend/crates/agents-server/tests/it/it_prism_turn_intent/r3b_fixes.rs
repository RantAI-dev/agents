//! Integration tests for Worker R3b fixes on turn head tracking, follow-ups, retry,
//! migration 0061, validation claim ownership, and stranded repair recovery.
use super::*;

use agents_auth::sessions::{ActorRef, Principal};
use agents_server::routes_prisms_billing::prism_checks;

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
async fn focused_or_attached_older_version_conflicts_instead_of_overwriting_v2() -> TestResult {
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
    // Advance Prism to published v2 via Studio.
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

    // Focus older v1 and have the model emit an update with the same slug: must conflict, not overwrite v2.
    fx.stub.enqueue(&Fx::svg_tag("doc", "FROMV1_FOCUS"))?;
    fx.turn(
        chat,
        json!({
            "content": "tweak this",
            "focusPrism": { "prismId": prism_id, "version": 1 }
        }),
    )
    .await?;
    assert_eq!(
        fx.versions(prism_id).await?.len(),
        2,
        "focused v1 must NOT overwrite published v2"
    );
    let reg = fx.registry(chat).await?;
    let occs = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .ok_or("occurrences")?;
    let conflict_occ = occs.get(1).ok_or("conflict occurrence")?;
    assert_eq!(
        conflict_occ.get("outcome").and_then(Value::as_str),
        Some("conflict"),
        "{conflict_occ}"
    );
    assert_eq!(
        conflict_occ.get("baseVersion").and_then(Value::as_i64),
        Some(1),
        "{conflict_occ}"
    );

    // Attach older v1 via prismRefs and emit an update with the same slug: must also conflict.
    fx.stub.enqueue(&Fx::svg_tag("doc", "FROMV1_ATTACH"))?;
    fx.turn(
        chat,
        json!({
            "content": "update attached",
            "prismRefs": [{ "prismId": prism_id, "version": 1 }]
        }),
    )
    .await?;
    assert_eq!(
        fx.versions(prism_id).await?.len(),
        2,
        "attached v1 must NOT overwrite published v2"
    );
    Ok(())
}

#[tokio::test]
async fn unfocused_followup_with_invalid_v2_saves_v3_without_false_conflict() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let v1 = deck_json("V1_OK", "16:9");
    fx.stub.enqueue(&deck_tag("deck", &v1))?;
    fx.turn(
        chat,
        json!({ "content": "make a deck", "prismIntent": { "create": { "kind": "deck" } } }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let prism_id: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id")?,
    )?;
    // Wait for v1 validation to settle ok so v1 is published.
    for _ in 0..100 {
        let (_, detail) = fx
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism_id}"),
                &fx.tok_owner,
                None,
            )
            .await?;
        if detail
            .pointer("/prism/publishedVersion")
            .and_then(Value::as_i64)
            == Some(1)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Add an invalid AI v2 so published = 1, latest = 2.
    let v2_bad = deck_json("V2_BAD", "4:3");
    let (status, v2_res) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism_id}/versions"),
            &fx.tok_owner,
            Some(json!({ "bodyContent": v2_bad, "origin": "ai", "expectedBaseVersion": 1 })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{v2_res}");

    // Unfocused follow-up sees published v1 while observing physical latest = 2; its valid answer
    // must save cleanly as v3 rather than falsely conflicting.
    let v3_ok = deck_json("V3_OK", "16:9");
    fx.stub.enqueue(&deck_tag("deck", &v3_ok))?;
    fx.turn(chat, json!({ "content": "fix the heading" }))
        .await?;
    let versions = fx.versions(prism_id).await?;
    assert_eq!(
        versions.len(),
        3,
        "unfocused follow-up with invalid v2 should advance to v3 without false conflict"
    );
    Ok(())
}

#[tokio::test]
async fn unpublished_bound_prism_stays_known_and_versions_instead_of_forking() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let v1_bad = deck_json("BROKEN_V1", "4:3");
    fx.stub.enqueue(&deck_tag("deck", &v1_bad))?;
    // Repair reply fails to produce a valid deck, leaving v1 invalid and publishedVersion = None.
    fx.stub.enqueue("not a valid deck")?;
    fx.turn(
        chat,
        json!({ "content": "make a deck", "prismIntent": { "create": { "kind": "deck" } } }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let prism_id: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id")?,
    )?;
    for _ in 0..100 {
        let (_, detail) = fx
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism_id}"),
                &fx.tok_owner,
                None,
            )
            .await?;
        if detail
            .pointer("/versions/0/validationStatus")
            .and_then(Value::as_str)
            == Some("invalid")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Follow-up reusing the same slug must version the existing Prism instead of forking a second one.
    let v2_ok = deck_json("FIXED_V2", "16:9");
    fx.stub.enqueue(&deck_tag("deck", &v2_ok))?;
    fx.turn(chat, json!({ "content": "try again with 16:9" }))
        .await?;
    let reg = fx.registry(chat).await?;
    let occs = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .ok_or("occurrences")?;
    assert_eq!(occs.len(), 2, "{reg}");
    let second_prism: Uuid = serde_json::from_value(
        occs.get(1)
            .and_then(|o| o.get("prismId"))
            .cloned()
            .ok_or("second prism id")?,
    )?;
    assert_eq!(
        second_prism, prism_id,
        "unpublished bound Prism must not fork a duplicate Prism"
    );
    assert_eq!(fx.versions(prism_id).await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn retry_restores_stored_prisms_enabled_preference() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    // Turn Prisms OFF in user preferences.
    fx.set_prisms_pref(false).await?;

    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue("plain answer")?;
    fx.turn(chat, json!({ "content": "hello world" })).await?;

    let messages = fx.chat_messages(chat).await?;
    let first_user = messages
        .iter()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .ok_or("first user")?;
    let first_user_id = first_user
        .get("id")
        .and_then(Value::as_str)
        .ok_or("first user id")?
        .to_owned();
    assert_eq!(
        first_user
            .pointer("/requestContext/prismsEnabled")
            .and_then(Value::as_bool),
        Some(false),
        "{first_user}"
    );

    // Explicit prismIntent still enables Prisms even when preference is false.
    fx.stub.enqueue(&Fx::svg_tag("explicit", "OK"))?;
    fx.turn(
        chat,
        json!({
            "content": "make svg",
            "prismIntent": { "create": { "kind": "svg" } }
        }),
    )
    .await?;
    let messages = fx.chat_messages(chat).await?;
    let second_user = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .nth(1)
        .ok_or("second user")?;
    assert_eq!(
        second_user
            .pointer("/requestContext/prismsEnabled")
            .and_then(Value::as_bool),
        Some(true),
        "{second_user}"
    );

    // Now turn Prisms ON in user preferences, and retry the first message.
    fx.set_prisms_pref(true).await?;

    fx.stub.enqueue("retried plain answer")?;
    let (status, text) = fx
        .post_message(&fx.tok_owner, chat, json!({ "retryOf": first_user_id }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let messages = fx.chat_messages(chat).await?;
    let retried_user = messages
        .iter()
        .rfind(|m| m.get("role").and_then(Value::as_str) == Some("user"))
        .ok_or("retried user")?;
    assert_eq!(
        retried_user
            .pointer("/requestContext/prismsEnabled")
            .and_then(Value::as_bool),
        Some(false),
        "retry must restore stored prismsEnabled=false instead of current user preference: {retried_user}"
    );
    Ok(())
}

#[tokio::test]
async fn migration_0061_blocks_unvalidated_renderable_ai_but_publishes_markdown_ai() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let html_id = Uuid::now_v7();
    let md_id = Uuid::now_v7();
    let person_id = Uuid::now_v7();
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    for (id, kind, origin, saved_by_person, status) in [
        (html_id, "html", "ai", false, "unchecked"),
        (md_id, "markdown", "ai", false, "unchecked"),
        (person_id, "html", "person", true, "invalid"),
    ] {
        sqlx::query(
            "INSERT INTO prisms (id, tenant_id, owner_user_id, kind, title, latest_version) \
             VALUES ($1, $2, $3, $4, 'Test', 1)",
        )
        .bind(id)
        .bind(fx.tenant_a.as_uuid())
        .bind(fx.owner.as_uuid())
        .bind(kind)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, validation_status, origin, saved_by_person) \
             VALUES ($1, $2, $3, 1, $4, $5, 'body', $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(id)
        .bind(format!("k/{id}/1"))
        .bind(sha256_hex("body"))
        .bind(status)
        .bind(origin)
        .bind(saved_by_person)
        .execute(tx.conn())
        .await?;
    }
    let html_pub: Option<i32> = sqlx::query_scalar("SELECT prism_current_version($1, $2)")
        .bind(fx.tenant_a.as_uuid())
        .bind(html_id)
        .fetch_one(tx.conn())
        .await?;
    let md_pub: Option<i32> = sqlx::query_scalar("SELECT prism_current_version($1, $2)")
        .bind(fx.tenant_a.as_uuid())
        .bind(md_id)
        .fetch_one(tx.conn())
        .await?;
    let person_pub: Option<i32> = sqlx::query_scalar("SELECT prism_current_version($1, $2)")
        .bind(fx.tenant_a.as_uuid())
        .bind(person_id)
        .fetch_one(tx.conn())
        .await?;
    tx.commit().await?;

    assert_eq!(
        html_pub, None,
        "unchecked renderable AI HTML must not publish"
    );
    assert_eq!(
        md_pub,
        Some(1),
        "unchecked non-renderable AI Markdown must publish"
    );
    assert_eq!(person_pub, Some(1), "person-saved HTML must publish");
    Ok(())
}

#[tokio::test]
async fn reclaimed_validation_claim_cannot_be_overwritten_by_stale_worker() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let prism_id = Uuid::now_v7();
    let body = "<svg><rect width=\"10\" height=\"10\"/></svg>";
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "INSERT INTO prisms (id, tenant_id, owner_user_id, kind, title, latest_version) \
             VALUES ($1, $2, $3, 'svg', 'Claim Test', 1)",
        )
        .bind(prism_id)
        .bind(fx.tenant_a.as_uuid())
        .bind(fx.owner.as_uuid())
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, validation_status, origin, saved_by_person) \
             VALUES ($1, $2, $3, 1, $4, $5, $6, 'pending', 'ai', false)",
        )
        .bind(Uuid::now_v7())
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .bind(format!("k/{prism_id}/1"))
        .bind(sha256_hex(body))
        .bind(body)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    let principal = Principal::background(ActorRef::new(fx.tenant_a, fx.owner));
    let (_, stale_claim_ts) =
        agents_server::routes_prisms_billing::prism_validate::claim_version_for_check(
            &fx.state, &principal, prism_id, 1,
        )
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("worker 1 claim")?;

    // Age worker 1's claim past the 10-minute stale window, then let worker 2 reclaim & finish ok.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_versions SET validation_checked_at = now() - interval '15 minutes' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }
    let (_, fresh_claim_ts) =
        agents_server::routes_prisms_billing::prism_validate::claim_version_for_check(
            &fx.state, &principal, prism_id, 1,
        )
        .await
        .map_err(|e| format!("{e:?}"))?
        .ok_or("worker 2 reclaim")?;
    let ok_outcome = agents_server::routes_prisms_billing::prism_validate::ValidationOutcome {
        status: "ok",
        diagnostics: Vec::new(),
    };
    let (applied_fresh, _) =
        agents_server::routes_prisms_billing::prism_validate::finish_validation(
            &fx.state,
            &principal,
            prism_id,
            1,
            fresh_claim_ts,
            &ok_outcome,
            None,
        )
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(applied_fresh, "reclaiming worker's outcome must apply");

    // Stale worker 1 finishes late with 'invalid': must be discarded!
    let stale_outcome = agents_server::routes_prisms_billing::prism_validate::ValidationOutcome {
        status: "invalid",
        diagnostics: vec!["stale error".to_owned()],
    };
    let (applied_stale, view) =
        agents_server::routes_prisms_billing::prism_validate::finish_validation(
            &fx.state,
            &principal,
            prism_id,
            1,
            stale_claim_ts,
            &stale_outcome,
            None,
        )
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(
        !applied_stale,
        "stale worker must not overwrite reclaimed outcome"
    );
    assert_eq!(view.validation_status, "ok");
    Ok(())
}

#[tokio::test]
async fn stranded_invalid_ai_version_without_repair_claim_is_recovered_by_worker() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    // Hold post-commit checks at the gate so we can simulate a crash right after finish_validation(invalid).
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fx.state.prism_check_gate = Some(Arc::clone(&gate));
    fx.rebuild();

    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(
        "<rantai-artifact id=\"icon\" kind=\"svg\" title=\"Icon\"><svg><rect></svg></rantai-artifact>",
    )?;
    fx.turn(
        chat,
        json!({
            "content": "draw an icon",
            "model": "prime",
            "prismIntent": { "create": { "kind": "svg" } }
        }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let prism_id: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id")?,
    )?;

    // Simulate worker crash right after finish_validation(invalid), before repair_status was claimed.
    {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        sqlx::query(
            "UPDATE prism_versions \
             SET validation_status = 'invalid', \
                 validation_diagnostics = '[\"unclosed element <rect>\"]', \
                 validation_checked_at = now() - interval '10 seconds' \
             WHERE tenant_id = $1 AND prism_id = $2 AND version = 1",
        )
        .bind(fx.tenant_a.as_uuid())
        .bind(prism_id)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
    }

    // Release gate and run the durable worker hook once with a valid repair reply queued.
    fx.stub.enqueue(
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"10\" height=\"10\"/></svg>",
    )?;
    fx.state.prism_check_gate = None;
    let recovered = prism_checks::run_next_prism_check(&fx.state, Some(fx.tenant_a))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(
        recovered,
        "durable worker must recover stranded invalid AI version"
    );

    let reg = fx.registry(chat).await?;
    let occ = reg.pointer("/occurrences/0").ok_or("occurrence")?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(2), "{occ}");
    assert_eq!(
        occ.get("repairStatus").and_then(Value::as_str),
        Some("repaired"),
        "{occ}"
    );
    assert_eq!(
        occ.get("validationStatus").and_then(Value::as_str),
        Some("ok"),
        "{occ}"
    );

    // Running again must find nothing left (repair runs at most once).
    let again = prism_checks::run_next_prism_check(&fx.state, Some(fx.tenant_a))
        .await
        .map_err(|e| format!("{e:?}"))?;
    assert!(!again, "recovered repair must not run a second time");
    Ok(())
}
