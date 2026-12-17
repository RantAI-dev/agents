//! Motion Prism saves reject an invalid scene JSON body and store a valid one.
use super::*;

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

#[tokio::test]
async fn invalid_motion_scene_is_refused_and_a_valid_one_is_saved() -> TestResult {
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let bad = motion_scene(60);
    let good = motion_scene(30);

    let chat = fx.chat(false).await?;
    let bad_message = fx
        .message(
            chat,
            &tag("film", "motion", "Film", &bad),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx
        .save(&fx.tok_owner, chat, bad_message, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("motion_invalid"),
        "{value}"
    );
    assert_eq!(
        value.pointer("/error/details/code").and_then(Value::as_str),
        Some("fps_unsupported"),
        "{value}"
    );
    assert_eq!(
        value.pointer("/error/details/path").and_then(Value::as_str),
        Some("/fps"),
        "{value}"
    );

    let good_message = fx
        .message(
            chat,
            &tag("film", "motion", "Film", &good),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx
        .save(&fx.tok_owner, chat, good_message, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let saved: SaveChatPrismResponse = serde_json::from_value(value)?;
    assert_eq!(saved.kind, "motion");
    assert_eq!(saved.latest_version, 1);
    let detail = fx.prism(saved.prism_id).await?;
    assert_eq!(detail.prism.kind, "motion");
    let version = detail
        .versions
        .iter()
        .find(|version| version.version == 1)
        .ok_or("v1 missing")?;
    assert_eq!(version.body_content, good);

    let (status, value) = fx
        .call_with_key(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "motion", "title": "Studio Motion", "entryFile": "motion.json",
                "bodyContent": bad, "files": []
            })),
            &format!("motion-save-{}", Uuid::now_v7()),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("motion_invalid"),
        "{value}"
    );

    let (status, value) = fx
        .call_with_key(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "motion", "title": "Studio Motion", "entryFile": "motion.json",
                "bodyContent": good, "files": []
            })),
            &format!("motion-save-{}", Uuid::now_v7()),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let prism: PrismDto = serde_json::from_value(value)?;
    assert_eq!(prism.kind, "motion");
    assert_eq!(prism.validation_status, "ok");
    assert_eq!(prism.published_version, Some(1));

    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", prism.id),
            &fx.tok_owner,
            Some(json!({ "expectedBaseVersion": 1, "bodyContent": bad })),
        )
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("motion_invalid"),
        "{value}"
    );

    let (status, value) = fx
        .call(
            Method::POST,
            &format!("/v1/prisms/{}/versions", prism.id),
            &fx.tok_owner,
            Some(json!({ "expectedBaseVersion": 1, "bodyContent": good })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value.get("validationStatus").and_then(Value::as_str),
        Some("ok")
    );
    assert_eq!(fx.prism(prism.id).await?.versions.len(), 2);
    Ok(())
}

fn scene_schema(schema: u8) -> String {
    json!({
        "schema": schema,
        "width": 1920,
        "height": 1080,
        "fps": 30,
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

/// Saved schema-2 scenes are gated by `MOTION_MAX_SCHEMA`; re-exec the test binary with both
/// env states so process-wide settings never race the rest of this suite.
#[tokio::test]
async fn motion_max_schema_gates_schema2_saves() -> TestResult {
    if std::env::var("MOTION_SCHEMA_SAVE_CHILD").is_err() {
        let exe = std::env::current_exe()?;
        for (mode, expected) in [("default", "reject"), ("schema2", "accept")] {
            let mut command = tokio::process::Command::new(&exe);
            command
                .args(["motion_max_schema_gates_schema2_saves", "--nocapture"])
                .env("MOTION_SCHEMA_SAVE_CHILD", mode);
            if mode == "schema2" {
                command.env("MOTION_MAX_SCHEMA", "2");
            } else {
                command.env_remove("MOTION_MAX_SCHEMA");
            }
            let output = command.output().await?;
            assert!(
                output.status.success(),
                "{mode} child expected {expected} failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return Ok(());
    }
    let mode = std::env::var("MOTION_SCHEMA_SAVE_CHILD")?;
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    // Owner positive control: schema 1 is always accepted.
    let (status, value) = fx
        .call_with_key(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "motion", "title": "Motion One", "entryFile": "motion.json",
                "bodyContent": scene_schema(1), "files": []
            })),
            &format!("motion-schema-{}", Uuid::now_v7()),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    let prism_id = id(&value)?;

    let (status, value) = fx
        .call_with_key(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "motion", "title": "Motion Two", "entryFile": "motion.json",
                "bodyContent": scene_schema(2), "files": []
            })),
            &format!("motion-schema-{}", Uuid::now_v7()),
        )
        .await?;
    if mode == "default" {
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(
            value.pointer("/error/code").and_then(Value::as_str),
            Some("motion_invalid"),
            "{value}"
        );
        assert_eq!(
            value.pointer("/error/details/code").and_then(Value::as_str),
            Some("schema_unsupported"),
            "{value}"
        );
        // Version endpoint obeys the same gate.
        let (status, value) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                &fx.tok_owner,
                Some(json!({ "expectedBaseVersion": 1, "bodyContent": scene_schema(2) })),
            )
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(
            value.pointer("/error/details/code").and_then(Value::as_str),
            Some("schema_unsupported"),
            "{value}"
        );
        // Positive control on the version endpoint too.
        let (status, value) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                &fx.tok_owner,
                Some(json!({ "expectedBaseVersion": 1, "bodyContent": scene_schema(1) })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
    } else {
        assert_eq!(status, StatusCode::OK, "{value}");
        let prism: agents_server::routes_prisms_billing::dto::PrismDto =
            serde_json::from_value(value)?;
        assert_eq!(prism.kind, "motion");
        let detail = fx.prism(prism.id).await?;
        assert_eq!(
            detail.versions.first().map(|v| v.body_content.as_str()),
            Some(scene_schema(2).as_str())
        );
        let (status, value) = fx
            .call(
                Method::POST,
                &format!("/v1/prisms/{prism_id}/versions"),
                &fx.tok_owner,
                Some(json!({ "expectedBaseVersion": 1, "bodyContent": scene_schema(2) })),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{value}");
    }
    Ok(())
}

async fn motion_prism_count(fx: &Fx) -> Result<i64, Box<dyn Error>> {
    let mut tx = fx.pool.begin_tenant(fx.tenant_a, Some(fx.owner)).await?;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM prisms WHERE tenant_id = $1 AND kind = 'motion'")
            .bind(fx.tenant_a.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    tx.commit().await?;
    Ok(count)
}

/// Explicit chat save is a Motion writer: capability gates it and the schema ceiling is
/// enforced before a version row is inserted.
#[tokio::test]
async fn motion_explicit_save_is_switch_gated_and_schema_checked_before_insert() -> TestResult {
    if std::env::var("MOTION_SAVE_CHILD").is_err() {
        let exe = std::env::current_exe()?;
        for mode in ["off", "on"] {
            let mut command = tokio::process::Command::new(&exe);
            command
                .args([
                    "motion_explicit_save_is_switch_gated_and_schema_checked_before_insert",
                    "--nocapture",
                ])
                .env("MOTION_SAVE_CHILD", mode)
                .env_remove("MOTION_MAX_SCHEMA");
            if mode == "off" {
                command.env("MOTION_AUTHORING", "off");
            } else {
                command.env_remove("MOTION_AUTHORING");
            }
            let output = command.output().await?;
            assert!(
                output.status.success(),
                "{mode} save child failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return Ok(());
    }
    let mode = std::env::var("MOTION_SAVE_CHILD")?;
    let Some(fx) = Fx::new().await? else {
        return Ok(());
    };
    let good = motion_scene(30);
    let chat = fx.chat(false).await?;
    let message = fx
        .message(
            chat,
            &tag("film", "motion", "Film", &good),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    if mode == "off" {
        let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{value}");
        assert_eq!(
            value.pointer("/error/code").and_then(Value::as_str),
            Some("motion_disabled")
        );
        assert_eq!(motion_prism_count(&fx).await?, 0);
        return Ok(());
    }
    let (status, value) = fx.save(&fx.tok_owner, chat, message, 0, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(motion_prism_count(&fx).await?, 1);

    let chat_schema2 = fx.chat(false).await?;
    let schema2_message = fx
        .message(
            chat_schema2,
            &tag("film", "motion", "Film", &scene_schema(2)),
            "active",
            None,
            Some("completed"),
        )
        .await?;
    let (status, value) = fx
        .save(&fx.tok_owner, chat_schema2, schema2_message, 0, json!({}))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value.pointer("/error/code").and_then(Value::as_str),
        Some("motion_invalid")
    );
    assert_eq!(
        value.pointer("/error/details/code").and_then(Value::as_str),
        Some("schema_unsupported")
    );
    assert_eq!(
        motion_prism_count(&fx).await?,
        1,
        "schema-2 draft must not become a stored version or new Prism"
    );
    Ok(())
}
