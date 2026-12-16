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
        .call(
            Method::POST,
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "motion", "title": "Studio Motion", "entryFile": "motion.json",
                "bodyContent": bad, "files": []
            })),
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
            "/v1/prisms",
            &fx.tok_owner,
            Some(json!({
                "kind": "motion", "title": "Studio Motion", "entryFile": "motion.json",
                "bodyContent": good, "files": []
            })),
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
            Some(json!({ "bodyContent": bad })),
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
            Some(json!({ "bodyContent": good })),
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
