//! R2a: one published head, durable pending checks, manual origin, and endpoint repair.
use super::*;

use agents_server::routes_prisms_billing::prism_checks;
use tokio_util::sync::CancellationToken;

fn deck_body(heading: &str, aspect_ratio: &str, theme: &str, bullet: &str) -> String {
    format!(
        "{{\"title\":\"Review\",\"themeId\":\"{theme}\",\"aspectRatio\":\"{aspect_ratio}\",\
         \"slides\":[{{\"slideNumber\":1,\"layoutKind\":\"bullets\",\"heading\":\"{heading}\",\
         \"bullets\":[\"{bullet}\"],\"speakerNotes\":null}}]}}"
    )
}

fn keep_output_email() -> AiPolicy {
    let mut policy = AiPolicy::default();
    for rule in &mut policy.pii.builtins {
        if rule.entity == BuiltinEntity::Email {
            rule.output = PiiAction::Allow;
        }
    }
    policy
}

fn deck_tag(id: &str, body: &str) -> String {
    format!("<rantai-artifact id=\"{id}\" kind=\"deck\" title=\"Deck\">{body}</rantai-artifact>")
}

fn motion_scene(fps: u32) -> String {
    json!({
        "schema": 1,
        "width": 1920,
        "height": 1080,
        "fps": fps,
        "durationFrames": 90,
        "background": "#ffd382",
        "seed": 819,
        "assets": [],
        "scenes": [{
            "id": "reveal",
            "name": "Reveal",
            "startFrame": 0,
            "durationFrames": 90,
            "layers": [{
                "id": "dot",
                "type": "shape",
                "name": "Dot",
                "z": 0,
                "inFrame": 0,
                "outFrameExclusive": 90,
                "box": [900, 800, 120, 120],
                "shape": "ellipse",
                "fill": "#ff8a00"
            }]
        }]
    })
    .to_string()
}

fn motion_tag(id: &str, body: &str) -> String {
    format!("<rantai-artifact id=\"{id}\" kind=\"motion\" title=\"Film\">{body}</rantai-artifact>")
}

impl Fx {
    async fn create_deck(&self, title: &str, body: &str) -> TestResult<Uuid> {
        let (status, value) = self
            .call(
                Method::POST,
                "/v1/prisms",
                &self.tok_owner,
                Some(json!({
                    "kind": "deck", "title": title, "entryFile": "deck.json",
                    "bodyContent": body,
                    "files": [{ "path": "deck.json", "contentType": "application/json",
                                 "sizeBytes": body.len(), "sha256Hex": sha256_hex(body) }]
                })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        serde_json::from_value(
            value
                .get("id")
                .cloned()
                .ok_or("prism id missing in create response")?,
        )
        .map_err(Into::into)
    }

    async fn detail_json(&self, prism: Uuid) -> TestResult<Value> {
        let (status, value) = self
            .call(
                Method::GET,
                &format!("/v1/prisms/{prism}"),
                &self.tok_owner,
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(value)
    }

    async fn wait_version(&self, prism: Uuid, version: i64, wanted: &str) -> TestResult<Value> {
        for _ in 0..150 {
            let detail = self.detail_json(prism).await?;
            let found = detail
                .get("versions")
                .and_then(Value::as_array)
                .and_then(|rows| {
                    rows.iter()
                        .find(|v| v.get("version").and_then(Value::as_i64) == Some(version))
                })
                .cloned();
            if let Some(row) = found
                && row.get("validationStatus").and_then(Value::as_str) == Some(wanted)
            {
                return Ok(row);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(format!("version {version} never reached {wanted}").into())
    }

    async fn wait_occurrences(&self, chat: Uuid, wanted: &str, count: usize) -> TestResult<Value> {
        for _ in 0..150 {
            let reg = self.registry(chat).await?;
            let rows = reg
                .get("occurrences")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if rows.len() == count
                && rows
                    .iter()
                    .all(|o| o.get("validationStatus").and_then(Value::as_str) == Some(wanted))
            {
                return Ok(reg);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(format!("occurrences never reached {wanted}").into())
    }

    async fn insert_pending_deck_version(&self, prism: Uuid, body: &str) -> TestResult<()> {
        let mut tx = self
            .pool
            .begin_tenant(self.tenant_a, Some(self.owner))
            .await?;
        sqlx::query(
            "INSERT INTO prism_versions \
               (id, tenant_id, prism_id, version, manifest_object_key, content_sha256, \
                body_content, entry_file, created_at, validation_status, origin, saved_by_person) \
             VALUES ($1, $2, $3, 2, $4, $5, $6, 'deck.json', now() - interval '10 seconds', \
                     'pending', 'ai', false)",
        )
        .bind(Uuid::now_v7())
        .bind(self.tenant_a.as_uuid())
        .bind(prism)
        .bind(format!("k/{prism}/2"))
        .bind(sha256_hex(body))
        .bind(body)
        .execute(tx.conn())
        .await?;
        sqlx::query(
            "UPDATE prisms SET latest_version = 2, updated_at = now() \
             WHERE tenant_id = $1 AND id = $2",
        )
        .bind(self.tenant_a.as_uuid())
        .bind(prism)
        .execute(tx.conn())
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn default_share_version(&self, prism: Uuid) -> TestResult<Value> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism}/public-links"),
                &self.tok_owner,
                Some(json!({})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        Ok(value)
    }

    async fn default_duplicate_body(&self, prism: Uuid) -> TestResult<String> {
        let (status, value) = self
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism}/duplicate"),
                &self.tok_owner,
                Some(json!({})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
        let copy: Uuid =
            serde_json::from_value(value.get("id").cloned().ok_or("copy id missing")?)?;
        let detail = self.detail_json(copy).await?;
        Ok(detail
            .pointer("/versions/0/bodyContent")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    async fn follow_up_body(&self, chat: Uuid) -> TestResult<String> {
        self.stub.enqueue("noted")?;
        self.turn(chat, json!({ "content": "summarize the deck" }))
            .await?;
        Ok(self.stub.bodies().last().cloned().unwrap_or_default())
    }
}

#[tokio::test]
async fn published_head_stays_v1_while_ai_v2_is_pending_and_after_it_fails() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    let v1 = deck_body("V1MARKER", "16:9", "default", "One");
    let v2_broken = deck_body("V2MARKER", "4:3", "default", "Two");
    let prism = fx.create_deck("Published Deck", &v1).await?;
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fx.state.prism_check_gate = Some(Arc::clone(&gate));
    fx.rebuild();
    let chat = fx.chat(&fx.tok_owner, false).await?;

    // The AI edit writes pending v2 and its detached check waits at the gate.
    fx.stub.enqueue(&deck_tag("deck", &v2_broken))?;
    fx.turn(
        chat,
        json!({
            "content": "change the deck",
            "prismIntent": { "edit": { "prismId": prism, "version": 1 } }
        }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let occ = reg
        .pointer("/occurrences/0")
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(
        occ.get("validationStatus").and_then(Value::as_str),
        Some("pending"),
        "{occ}"
    );

    let check_before = |detail: Value, label: &str| -> TestResult<()> {
        assert_eq!(
            detail
                .pointer("/prism/publishedVersion")
                .and_then(Value::as_i64),
            Some(1),
            "{label}: {detail}"
        );
        assert_eq!(
            detail
                .pointer("/prism/currentVersion")
                .and_then(Value::as_i64),
            Some(1),
            "{label}: {detail}"
        );
        assert_eq!(
            detail
                .pointer("/prism/latestVersion")
                .and_then(Value::as_i64),
            Some(2),
            "{label}: {detail}"
        );
        Ok(())
    };
    let detail = fx.detail_json(prism).await?;
    check_before(detail, "before failure")?;
    let (_, list) = fx
        .call(Method::GET, "/v1/prisms", &fx.tok_owner, None)
        .await?;
    let listed = list
        .get("data")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|p| p.get("id").and_then(Value::as_str) == Some(&prism.to_string()))
        })
        .cloned()
        .unwrap_or(Value::Null);
    assert_eq!(
        listed.get("publishedVersion").and_then(Value::as_i64),
        Some(1),
        "{listed}"
    );
    let share = fx.default_share_version(prism).await?;
    assert_eq!(share.get("version").and_then(Value::as_i64), Some(1));
    assert!(
        fx.default_duplicate_body(prism).await?.contains("V1MARKER"),
        "default duplicate must copy v1"
    );
    let explicit_v2 = call_optional(
        &fx.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/2/render"),
        Some(&fx.tok_owner),
        None,
    )
    .await?;
    assert_eq!(explicit_v2.status(), StatusCode::OK);
    let rendered = String::from_utf8(explicit_v2.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(rendered.contains("V2MARKER"), "explicit v2 stays openable");
    let follow = fx.follow_up_body(chat).await?;
    assert!(
        follow.contains("V1MARKER"),
        "follow-up source is v1: {follow}"
    );
    assert!(
        !follow.contains("V2MARKER"),
        "v2 leaked into follow-up: {follow}"
    );

    // The repair reply cannot become a version, so v2 settles invalid.
    fx.stub.enqueue("not a deck")?;
    gate.add_permits(1);
    fx.wait_version(prism, 2, "invalid").await?;

    let detail = fx.detail_json(prism).await?;
    check_before(detail, "after failure")?;
    let share = fx.default_share_version(prism).await?;
    assert_eq!(share.get("version").and_then(Value::as_i64), Some(1));
    assert!(
        fx.default_duplicate_body(prism).await?.contains("V1MARKER"),
        "default duplicate still copies v1"
    );
    let published_render = call_optional(
        &fx.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/1/render"),
        Some(&fx.tok_owner),
        None,
    )
    .await?;
    assert_eq!(published_render.status(), StatusCode::OK);
    let published_html = String::from_utf8(
        published_render
            .into_body()
            .collect()
            .await?
            .to_bytes()
            .to_vec(),
    )?;
    assert!(published_html.contains("V1MARKER"));
    let explicit_v2 = call_optional(
        &fx.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/2/render"),
        Some(&fx.tok_owner),
        None,
    )
    .await?;
    assert_eq!(explicit_v2.status(), StatusCode::OK);
    let follow = fx.follow_up_body(chat).await?;
    assert!(
        follow.contains("V1MARKER"),
        "follow-up source is v1 after failure: {follow}"
    );
    assert!(
        !follow.contains("V2MARKER"),
        "v2 leaked into follow-up: {follow}"
    );
    Ok(())
}

#[tokio::test]
async fn no_published_head_refuses_default_share_and_duplicate_but_opens_explicit_version()
-> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let broken = deck_body("BROKENMARK", "4:3", "default", "One");
    fx.stub.enqueue(&deck_tag("deck", &broken))?;
    fx.stub.enqueue("not a deck")?;
    fx.turn(
        chat,
        json!({
            "content": "make a deck",
            "prismIntent": { "create": { "kind": "deck" } }
        }),
    )
    .await?;
    let reg = fx.wait_occurrences(chat, "invalid", 1).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id missing")?,
    )?;
    let detail = fx.detail_json(prism).await?;
    assert_eq!(
        detail
            .pointer("/prism/publishedVersion")
            .and_then(Value::as_i64),
        None,
        "{detail}"
    );
    assert_eq!(
        detail
            .pointer("/prism/currentVersion")
            .and_then(Value::as_i64),
        None,
        "{detail}"
    );
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/public-links"),
            &fx.tok_owner,
            Some(json!({})),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("conflict")
    );
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/duplicate"),
            &fx.tok_owner,
            Some(json!({})),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    let opened = call_optional(
        &fx.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/1/render"),
        Some(&fx.tok_owner),
        None,
    )
    .await?;
    assert_eq!(opened.status(), StatusCode::OK);
    let html = String::from_utf8(opened.into_body().collect().await?.to_bytes().to_vec())?;
    assert!(html.contains("BROKENMARK"));
    let explicit_share = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/public-links"),
            &fx.tok_owner,
            Some(json!({ "version": 1 })),
        )
        .await?;
    assert_eq!(explicit_share.0, StatusCode::OK, "{}", explicit_share.1);
    Ok(())
}

#[tokio::test]
async fn person_manual_broken_save_is_published_but_ai_manual_broken_save_is_not() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let valid = deck_body("V1", "16:9", "default", "One");
    let broken = deck_body("BROKEN", "4:3", "default", "Two");
    let prism = fx.create_deck("Person Deck", &valid).await?;
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{prism}/versions"),
            &fx.tok_owner,
            Some(json!({ "bodyContent": broken })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value.get("validationStatus").and_then(Value::as_str),
        Some("invalid")
    );
    let detail = fx.detail_json(prism).await?;
    assert_eq!(
        detail
            .pointer("/prism/publishedVersion")
            .and_then(Value::as_i64),
        Some(2),
        "{detail}"
    );

    let ai_prism = fx.create_deck("AI Deck", &valid).await?;
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{ai_prism}/versions"),
            &fx.tok_owner,
            Some(json!({ "bodyContent": broken, "origin": "ai" })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value.get("validationStatus").and_then(Value::as_str),
        Some("invalid")
    );
    let detail = fx.detail_json(ai_prism).await?;
    assert_eq!(
        detail
            .pointer("/prism/publishedVersion")
            .and_then(Value::as_i64),
        Some(1),
        "an AI manual save of a broken version is not published: {detail}"
    );
    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{ai_prism}/versions"),
            &fx.tok_owner,
            Some(json!({ "bodyContent": valid, "origin": "ai" })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value.get("validationStatus").and_then(Value::as_str),
        Some("ok")
    );
    let detail = fx.detail_json(ai_prism).await?;
    assert_eq!(
        detail
            .pointer("/prism/publishedVersion")
            .and_then(Value::as_i64),
        Some(3),
        "a passing AI version is publishable: {detail}"
    );
    Ok(())
}

#[tokio::test]
async fn pending_artifacts_wait_at_the_gate_and_then_reach_their_final_state() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fx.state.prism_check_gate = Some(Arc::clone(&gate));
    fx.rebuild();
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let first = deck_body("FIRSTOK", "16:9", "default", "One");
    let second = deck_body("SECONDOK", "16:9", "corporate", "Two");
    let answer = format!(
        "Here they are.\n{}\n{}",
        deck_tag("one", &first),
        deck_tag("two", &second)
    );
    fx.stub.enqueue(&answer)?;
    fx.turn(
        chat,
        json!({
            "content": "make two decks",
            "prismIntent": { "create": { "kind": "deck" } }
        }),
    )
    .await?;
    let reg = fx.registry(chat).await?;
    let rows = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(rows.len(), 2, "{reg}");
    assert!(
        rows.iter()
            .all(|o| o.get("validationStatus").and_then(Value::as_str) == Some("pending")),
        "both artifacts must read pending before the worker claims: {reg}"
    );
    assert!(
        reg.get("bindings")
            .and_then(Value::as_array)
            .is_some_and(|b| b
                .iter()
                .all(|row| row.get("validationStatus").and_then(Value::as_str) == Some("pending"))),
        "bindings expose pending too: {reg}"
    );

    gate.add_permits(1);
    let reg = fx.wait_occurrences(chat, "ok", 2).await?;
    for occurrence in reg
        .get("occurrences")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
    {
        let prism: Uuid =
            serde_json::from_value(occurrence.get("prismId").cloned().ok_or("prism id")?)?;
        let detail = fx.detail_json(prism).await?;
        assert_eq!(
            detail
                .pointer("/prism/publishedVersion")
                .and_then(Value::as_i64),
            Some(1),
            "{detail}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_simulated_restart_leaves_pending_work_for_a_new_worker() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    let v1 = deck_body("BASE", "16:9", "default", "One");
    let prism = fx.create_deck("Restart Deck", &v1).await?;
    let pending = deck_body("AFTERRESTART", "16:9", "default", "Two");
    fx.insert_pending_deck_version(prism, &pending).await?;

    // Start a worker, drop it before its first claim, then start a new one.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fx.state.prism_check_gate = Some(Arc::clone(&gate));
    fx.rebuild();
    let state = fx.state.clone();
    let tenant = fx.tenant_a;
    let dropped = tokio::spawn(async move {
        let _ = prism_checks::run_next_prism_check(&state, Some(tenant)).await;
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    dropped.abort();
    let _ = dropped.await;

    fx.state.prism_check_gate = None;
    fx.rebuild();
    let token = CancellationToken::new();
    let worker = tokio::spawn(prism_checks::run_worker_loop_for(
        fx.state.clone(),
        Some(fx.tenant_a),
        token.clone(),
    ));
    let row = fx.wait_version(prism, 2, "ok").await?;
    token.cancel();
    let _ = worker.await;
    assert_eq!(
        row.get("validationStatus").and_then(Value::as_str),
        Some("ok")
    );
    let detail = fx.detail_json(prism).await?;
    assert_eq!(
        detail
            .pointer("/prism/publishedVersion")
            .and_then(Value::as_i64),
        Some(2),
        "{detail}"
    );
    Ok(())
}

#[tokio::test]
async fn two_workers_claiming_together_check_a_version_once() -> TestResult {
    let Some(mut fx) = Fx::new().await? else {
        return Ok(());
    };
    let v1 = deck_body("BASE", "16:9", "default", "One");
    let prism = fx.create_deck("Race Deck", &v1).await?;
    let pending = deck_body("ONCECHECK", "16:9", "default", "Two");
    fx.insert_pending_deck_version(prism, &pending).await?;

    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    fx.state.prism_check_gate = Some(Arc::clone(&gate));
    fx.rebuild();
    let first_state = fx.state.clone();
    let second_state = fx.state.clone();
    let tenant = fx.tenant_a;
    let first = tokio::spawn(async move {
        prism_checks::run_next_prism_check(&first_state, Some(tenant)).await
    });
    let second = tokio::spawn(async move {
        prism_checks::run_next_prism_check(&second_state, Some(tenant)).await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.add_permits(2);
    let one = first
        .await?
        .map_err(|err| format!("worker one failed: {}", err.code.as_str()))?;
    let two = second
        .await?
        .map_err(|err| format!("worker two failed: {}", err.code.as_str()))?;
    assert_eq!(
        usize::from(one) + usize::from(two),
        1,
        "exactly one worker claims and checks the version"
    );
    fx.wait_version(prism, 2, "ok").await?;
    Ok(())
}

#[tokio::test]
async fn saving_an_answer_through_the_endpoint_repairs_once_and_replay_costs_nothing() -> TestResult
{
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    fx.set_policy(&keep_output_email()).await?;
    fx.set_prisms_pref(false).await?;
    let chat = fx.chat(&fx.tok_owner, false).await?;
    let email = "budi.santoso@example.co.id";
    let broken = deck_body("", "16:9", "default", email);
    fx.stub.enqueue(&deck_tag("deck", &broken))?;
    fx.turn(chat, json!({ "content": "make a deck" })).await?;
    let messages = fx.chat_messages(chat).await?;
    let message_id = Fx::assistant_message_id(&messages, "Review")?;
    assert_eq!(
        fx.registry(chat)
            .await?
            .get("occurrences")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0),
        "prisms off saves nothing before the endpoint is called"
    );

    let fixed = deck_body("FixedByEndpoint", "16:9", "default", "[EMAIL_1]");
    fx.stub.enqueue(&fixed)?;
    let (status, value) = fx.save_artifact(chat, &message_id, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value.get("validationStatus").and_then(Value::as_str),
        Some("pending"),
        "{value}"
    );
    let occ = fx.wait_repair(chat, "repaired").await?;
    assert_eq!(occ.get("version").and_then(Value::as_i64), Some(2));
    assert_eq!(
        occ.get("validationStatus").and_then(Value::as_str),
        Some("ok")
    );
    let prism: Uuid = serde_json::from_value(occ.get("prismId").cloned().ok_or("prism id")?)?;
    let versions = fx.versions(prism).await?;
    let repaired = versions
        .iter()
        .find(|(version, _)| *version == 2)
        .ok_or("repaired version missing")?;
    assert!(
        repaired.1.contains("FixedByEndpoint") && repaired.1.contains(email),
        "repaired body restores the person's email: {repaired:?}"
    );
    let bodies = fx.stub.bodies();
    let repair_indices: Vec<usize> = bodies
        .iter()
        .enumerate()
        .filter(|(_, body)| body.contains("failed its build check"))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(repair_indices.len(), 1, "exactly one repair attempted");
    let repair_index = *repair_indices.first().ok_or("repair call missing")?;
    let repair_body = bodies.get(repair_index).cloned().unwrap_or_default();
    assert!(repair_body.contains("[EMAIL_1]"), "{repair_body}");
    assert!(
        !repair_body.contains(email),
        "the repair model must see the tenant policy's placeholder: {repair_body}"
    );
    assert_eq!(
        fx.stub.model_of(repair_index),
        "stub-model",
        "the endpoint repair preserves the generation model"
    );
    let paid = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM usage_events WHERE purpose = 'prism_repair'",
        )
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        count
    };
    assert_eq!(paid, 1, "one paid repair");

    // Replaying the same save attempts no repair and costs nothing.
    let (status, replay) = fx.save_artifact(chat, &message_id, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{replay}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let repair_calls = fx
        .stub
        .bodies()
        .iter()
        .filter(|body| body.contains("failed its build check"))
        .count();
    assert_eq!(repair_calls, 1, "replay attempted no repair");
    let paid_after = {
        let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM usage_events WHERE purpose = 'prism_repair'",
        )
        .fetch_one(tx.conn())
        .await?;
        tx.commit().await?;
        count
    };
    assert_eq!(paid_after, 1, "replay cost nothing");
    Ok(())
}

#[tokio::test]
async fn invalid_motion_scene_in_a_turn_is_not_stored_and_repair_never_runs() -> TestResult {
    if !crate::common::enter_motion_enabled_test().await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&motion_tag("film", &motion_scene(60)))?;
    // The repair reply is never requested because no invalid Motion version is stored.
    fx.stub.enqueue("not a motion scene")?;
    fx.turn(chat, json!({ "content": "make a film" })).await?;

    let reg = fx.registry(chat).await?;
    let occurrences = reg
        .get("occurrences")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    assert_eq!(
        occurrences, 0,
        "an invalid Motion AI draft must not become a stored version: {reg}"
    );
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let motion_prisms: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM prisms WHERE tenant_id = $1 AND kind = 'motion'",
    )
    .bind(fx.tenant_a.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    tx.commit().await?;
    assert_eq!(motion_prisms, 0, "no Motion Prism row is created");
    Ok(())
}

#[tokio::test]
async fn valid_motion_scene_in_a_turn_is_checked_ok_and_published() -> TestResult {
    if !crate::common::enter_motion_enabled_test().await? {
        return Ok(());
    }
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let chat = fx.chat(&fx.tok_owner, false).await?;
    fx.stub.enqueue(&motion_tag("film", &motion_scene(30)))?;
    fx.turn(chat, json!({ "content": "make a film" })).await?;

    let reg = fx.registry(chat).await?;
    let prism: Uuid = serde_json::from_value(
        reg.pointer("/occurrences/0/prismId")
            .cloned()
            .ok_or("prism id missing")?,
    )?;
    let _row = fx.wait_version(prism, 1, "ok").await?;
    let detail = fx.detail_json(prism).await?;
    assert_eq!(
        detail
            .pointer("/prism/publishedVersion")
            .and_then(Value::as_i64),
        Some(1),
        "{detail}"
    );
    assert_eq!(
        detail.pointer("/prism/kind").and_then(Value::as_str),
        Some("motion")
    );
    Ok(())
}
