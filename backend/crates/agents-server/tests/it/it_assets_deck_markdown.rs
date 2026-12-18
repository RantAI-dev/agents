//! P0 deck and Markdown visual assets: real Markdown image parsing, deck `visual` slots,
//! pins only for used refs, authorized media delivery, share/invite parity and fail-closed revoke.
#![allow(
    clippy::indexing_slicing,
    reason = "integration tests read fixed JSON fixture pointers"
)]

use axum::http::{Method, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::common::*;
use crate::it_assets::{confirm_token, drain_asset_jobs};
use crate::it_assets_vertical_slice::{
    App, artifact_tag, handle_for_label, inventory_assets, sse_text,
};

/// A 1x1 PNG with a different pixel from `TINY_PNG`, so its canonical bytes cannot match.
const DISTINCT_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xB8, 0xA0, 0x60, 0x00,
    0x00, 0x02, 0xE4, 0x01, 0x21, 0x02, 0xF0, 0x95, 0xE1, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn render_ok(html: &str, what: &str) {
    assert!(
        !html.contains("src=\"asset:"),
        "{what}: raw handle leaked into rendered image src"
    );
}

#[tokio::test]
async fn markdown_images_resolve_pins_and_preserve_code_and_literal_examples() -> TestResult<()> {
    let Some(app) = App::new("deckmd-markdown").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Markdown visuals").await?;
    let used_file = app.upload(owner, "Doc shot.png").await?;
    let unused_file = app
        .upload_bytes(owner, "Unused shot.png", DISTINCT_PNG)
        .await?;
    app.stub.enqueue_text("stored")?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "remember these images",
            "attachmentIds": [used_file, unused_file],
        }),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let used_asset = app.asset_id_for_attachment(used_file).await?;
    let unused_asset = app.asset_id_for_attachment(unused_file).await?;
    let used_b64 = app.canonical_base64(used_asset).await?;
    let unused_b64 = app.canonical_base64(unused_asset).await?;

    let unused_handle_slot = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let slot = std::sync::Arc::clone(&unused_handle_slot);
    app.stub.enqueue_dynamic(move |body| {
        let used = handle_for_label(body, "Doc shot").unwrap_or_else(|| "asset:a1".to_owned());
        let unused = handle_for_label(body, "Unused shot").unwrap_or_else(|| "asset:a2".to_owned());
        if let Ok(mut guard) = slot.lock() {
            *guard = unused.clone();
        }
        let markdown = format!(
            "# Launch\n\n\
             ![HR agent]({used})\n\n\
             `![inline code]({unused})` and literal text {unused}\n\n\
             ```md\n![fenced]({unused})\n```\n\n\
             ![Search icon](icon:lucide/search)\n"
        );
        sse_text(&artifact_tag(
            "markdown-visual",
            "markdown",
            "Visual doc",
            &markdown,
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "make the visual document",
            "prismIntent": {"create": {"kind": "markdown"}},
            "assetSelections": [
                {"assetId": used_asset, "use": "place"},
                {"assetId": unused_asset, "use": "place"}
            ],
        }),
    )
    .await?;
    let unused_handle = unused_handle_slot
        .lock()
        .map(|guard| guard.clone())
        .unwrap_or_default();
    assert!(!unused_handle.is_empty(), "inventory handle missing");
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism id")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let handles = app.version_asset_handles(owner, prism, version).await?;
    assert_eq!(
        handles.len(),
        2,
        "only the placed image and icon pin: {handles:?}"
    );
    assert!(
        handles.iter().any(|h| h == "icon:lucide/search"),
        "{handles:?}"
    );
    let pairs = app.version_asset_pairs(owner, prism, version).await?;
    assert!(
        pairs.iter().any(|(_, asset)| *asset == Some(used_asset)),
        "{pairs:?}"
    );
    assert!(
        pairs.iter().all(|(_, asset)| *asset != Some(unused_asset)),
        "unused handle pin leaked: {pairs:?}"
    );

    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await?;
    render_ok(&html, "markdown");
    assert!(html.contains(&used_b64), "markdown image bytes missing");
    assert!(
        !html.contains(&unused_b64),
        "code-fence handle must not be resolved"
    );
    assert!(html.contains("data:image/svg+xml;base64,"), "icon missing");
    assert!(
        html.contains(&format!("![fenced]({unused_handle})")),
        "literal code fence was rewritten"
    );
    assert!(
        html.contains(&format!("![inline code]({unused_handle})")),
        "literal code span was rewritten"
    );
    assert!(
        html.contains(&format!("literal text {unused_handle}")),
        "literal text changed"
    );
    let (status, diagnostics) = app.wait_validation(owner, prism, version).await?;
    assert_eq!(status, "ok", "{diagnostics:?}");

    // Version-scoped media delivery serves the exact pinned bytes, never a foreign/unknown handle.
    let media_handle = handles
        .iter()
        .find(|h| h.starts_with("asset:"))
        .map(String::as_str)
        .unwrap_or("asset:a1");
    let media = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/assets/content?handle={media_handle}"),
        owner,
        None,
    )
    .await?;
    assert_eq!(media.status(), StatusCode::OK);
    assert_eq!(
        media
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok()),
        Some("image/png")
    );
    let media_bytes = media.into_body().collect().await?.to_bytes();
    assert_eq!(STANDARD.encode(&media_bytes), used_b64);
    let outsider_media = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/assets/content?handle={media_handle}"),
        &app.env.outsider_token,
        None,
    )
    .await?;
    assert_eq!(outsider_media.status(), StatusCode::NOT_FOUND);
    let unknown_media = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/assets/content?handle=asset:a99"),
        owner,
        None,
    )
    .await?;
    assert_eq!(unknown_media.status(), StatusCode::NOT_FOUND);

    // Unknown handle in Markdown is saved with only the valid used pin, then rejected.
    app.stub.enqueue_text(&artifact_tag(
        "markdown-bad",
        "markdown",
        "Bad doc",
        "![Missing](asset:a99)\n",
    ))?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "document with an unknown handle",
            "prismIntent": {"create": {"kind": "markdown"}},
        }),
    )
    .await?;
    let reg = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/prisms"),
        owner,
        None,
        StatusCode::OK,
    )
    .await?;
    let bad = reg["occurrences"]
        .as_array()
        .and_then(|rows| rows.last())
        .cloned()
        .ok_or("bad occurrence")?;
    let bad_prism = Uuid::parse_str(bad["prismId"].as_str().ok_or("bad prism")?)?;
    let bad_version = bad["version"].as_i64().ok_or("bad version")?;
    let (status, diagnostics) = app.wait_validation(owner, bad_prism, bad_version).await?;
    assert_eq!(status, "invalid", "{diagnostics:?}");
    assert!(
        diagnostics.iter().any(|line| line.contains("asset:a99")),
        "{diagnostics:?}"
    );
    let bad_handles = app
        .version_asset_handles(owner, bad_prism, bad_version)
        .await?;
    assert!(bad_handles.is_empty(), "{bad_handles:?}");
    Ok(())
}

#[tokio::test]
async fn deck_visuals_render_left_right_background_in_render_export_and_share() -> TestResult<()> {
    let Some(app) = App::new("deckmd-deck").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Deck visuals").await?;
    let used_file = app.upload(owner, "Deck shot.png").await?;
    let unused_file = app.upload(owner, "Unused deck.png").await?;
    app.stub.enqueue_text("stored")?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "remember these images",
            "attachmentIds": [used_file, unused_file],
        }),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let used_asset = app.asset_id_for_attachment(used_file).await?;
    let unused_asset = app.asset_id_for_attachment(unused_file).await?;
    let used_b64 = app.canonical_base64(used_asset).await?;

    app.stub.enqueue_dynamic(|body| {
        let used = handle_for_label(body, "Deck shot").unwrap_or_else(|| "asset:a1".to_owned());
        let deck = json!({
            "title": "Launch",
            "themeId": "default",
            "aspectRatio": "16:9",
            "slides": [
                {"slideNumber":1,"layoutKind":"title","heading":"Launch","bullets":["Board update"],"speakerNotes":null,
                 "visual":{"ref":used,"alt":"Deck screenshot left","fit":"contain","position":"left"}},
                {"slideNumber":2,"layoutKind":"bullets","heading":"Why","bullets":["Fast","Simple"],"speakerNotes":null,
                 "visual":{"ref":used,"alt":"Deck screenshot right","fit":"cover","position":"right"}},
                {"slideNumber":3,"layoutKind":"diagram","heading":"Flow","bullets":["Ask","Ship"],"speakerNotes":null,
                 "visual":{"ref":used,"alt":"","fit":"cover","position":"background"}},
                {"slideNumber":4,"layoutKind":"bullets","heading":"Icon","bullets":["Search"],"speakerNotes":null,
                 "visual":{"ref":"icon:lucide/search","alt":"Search","fit":"contain","position":"left"}}
            ]
        });
        sse_text(&artifact_tag(
            "deck-visual",
            "deck",
            "Visual deck",
            &deck.to_string(),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "make the visual deck",
            "prismIntent": {"create": {"kind": "deck"}},
            "assetSelections": [
                {"assetId": used_asset, "use": "place"},
                {"assetId": unused_asset, "use": "place"}
            ],
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let handles = app.version_asset_handles(owner, prism, version).await?;
    assert_eq!(handles.len(), 2, "deck pins only used refs: {handles:?}");
    assert!(
        handles.iter().any(|h| h == "icon:lucide/search"),
        "{handles:?}"
    );
    let pairs = app.version_asset_pairs(owner, prism, version).await?;
    assert!(
        pairs.iter().any(|(_, asset)| *asset == Some(used_asset)),
        "{pairs:?}"
    );
    assert!(
        pairs.iter().all(|(_, asset)| *asset != Some(unused_asset)),
        "unused handle pin leaked: {pairs:?}"
    );
    let used_handle = pairs
        .iter()
        .find(|(_, asset)| *asset == Some(used_asset))
        .map(|(handle, _)| handle.clone())
        .ok_or("used deck handle")?;

    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await?;
    render_ok(&html, "deck");
    assert!(html.contains(&used_b64), "deck visual bytes missing");
    assert!(
        html.contains("data:image/svg+xml;base64,"),
        "deck icon missing"
    );
    assert!(html.contains("slide--visual-left"), "{html}");
    assert!(html.contains("slide--visual-right"), "{html}");
    assert!(html.contains("slide--visual-background"), "{html}");
    assert!(html.contains("slide__visual--left"), "{html}");
    assert!(html.contains("slide__visual--right"), "{html}");
    assert!(html.contains("slide__visual--background"), "{html}");
    assert!(html.contains("slide__visual-img--contain"), "{html}");
    assert!(html.contains("slide__visual-img--cover"), "{html}");
    assert!(html.contains("alt=\"Deck screenshot left\""), "{html}");
    assert!(html.contains("@media print"), "print CSS missing");
    let (status, diagnostics) = app.wait_validation(owner, prism, version).await?;
    assert_eq!(status, "ok", "{diagnostics:?}");

    let second_render = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(second_render.status(), StatusCode::OK);
    assert!(body_text(second_render).await?.contains(&used_b64));

    // Shared link and email invite embed the same version-pinned visual bytes.
    let link = json_expect(
        &app.app,
        Method::POST,
        &format!("/v1/prisms/{prism}/public-links"),
        owner,
        Some(json!({"version": version})),
        StatusCode::OK,
    )
    .await?;
    let share_token = link["token"].as_str().ok_or("share token")?.to_owned();
    let share = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/{share_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(share.status(), StatusCode::OK);
    let share_html = body_text(share).await?;
    assert!(share_html.contains(&used_b64), "share missing deck bytes");
    assert!(
        share_html.contains("slide--visual-left"),
        "share lost layout"
    );
    assert!(
        !share_html.contains("src=\"asset:"),
        "share leaked raw handle"
    );

    let grant = json_expect(
        &app.app,
        Method::POST,
        &format!("/v1/prisms/{prism}/grants"),
        owner,
        Some(json!({
            "principalKind": "user",
            "email": "guest@example.com",
            "accessLevel": "view",
            "version": version,
        })),
        StatusCode::OK,
    )
    .await?;
    let invite_url = grant["inviteUrl"].as_str().ok_or("invite url")?;
    let invite_token = invite_url
        .rsplit("/s/invite/")
        .next()
        .filter(|token| !token.is_empty())
        .ok_or("invite token")?;
    let invite = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/invite/{invite_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(invite.status(), StatusCode::OK);
    let invite_html = body_text(invite).await?;
    assert!(invite_html.contains(&used_b64), "invite missing deck bytes");
    assert!(
        !invite_html.contains("src=\"asset:"),
        "invite leaked raw handle"
    );

    // Revoking the asset fails closed in render, export, media delivery, share and invite.
    let challenge = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{used_asset}/revoke"),
        owner,
        Some(json!({})),
    )
    .await?;
    let challenge_body: Value = body_json(challenge).await?;
    let token = confirm_token(&challenge_body)?;
    let revoked = call(
        &app.app,
        Method::POST,
        &format!("/v1/assets/{used_asset}/revoke"),
        owner,
        Some(json!({"confirmToken": token})),
    )
    .await?;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);

    let after_render = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(after_render.status(), StatusCode::NOT_FOUND);
    let after_media = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/assets/content?handle={used_handle}"),
        owner,
        None,
    )
    .await?;
    assert_eq!(after_media.status(), StatusCode::NOT_FOUND);
    let after_share = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/{share_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(after_share.status(), StatusCode::NOT_FOUND);
    let after_invite = call_optional(
        &app.app,
        Method::GET,
        &format!("/s/invite/{invite_token}"),
        None,
        None,
    )
    .await?;
    assert_eq!(after_invite.status(), StatusCode::NOT_FOUND);
    assert!(!body_text(after_share).await?.contains(&used_b64));
    Ok(())
}

#[tokio::test]
async fn deck_without_visual_keeps_layout_and_pins_no_unused_images() -> TestResult<()> {
    let Some(app) = App::new("deckmd-plain").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Plain deck").await?;
    let file = app.upload(owner, "Selected but unused.png").await?;
    app.stub.enqueue_text("stored")?;
    app.turn(
        owner,
        chat,
        json!({"content": "remember", "attachmentIds": [file]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let asset = app.asset_id_for_attachment(file).await?;

    let deck = json!({
        "title": "Plain",
        "themeId": "default",
        "aspectRatio": "16:9",
        "slides": [
            {"slideNumber":1,"layoutKind":"title","heading":"Plain","bullets":["Board update"],"speakerNotes":null},
            {"slideNumber":2,"layoutKind":"bullets","heading":"Points","bullets":["One","Two"],"speakerNotes":null}
        ]
    });
    app.stub.enqueue_text(&artifact_tag(
        "deck-plain",
        "deck",
        "Plain deck",
        &deck.to_string(),
    ))?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "make a plain deck",
            "prismIntent": {"create": {"kind": "deck"}},
            "assetSelections": [{"assetId": asset, "use": "place"}],
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let handles = app.version_asset_handles(owner, prism, version).await?;
    assert!(
        handles.is_empty(),
        "unused selection must not pin: {handles:?}"
    );
    let res = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(res.status(), StatusCode::OK);
    let html = body_text(res).await?;
    assert!(html.contains(
        "<section class=\"slide slide--title is-active\" data-slide=\"1\" aria-label=\"Slide 1 of 2\"><div class=\"slide__inner\">"
    ), "plain deck slide markup changed: {html}");
    assert!(!html.contains("<figure"), "plain deck gained visual markup");
    // The visual classes always ship in the stylesheet; only an element would mean an image.
    assert!(
        !html.contains("<img class=\"slide__visual-img") && !html.contains("class=\"slide__visual"),
        "plain deck gained an image"
    );
    let (status, diagnostics) = app.wait_validation(owner, prism, version).await?;
    assert_eq!(status, "ok", "{diagnostics:?}");
    Ok(())
}

#[tokio::test]
async fn deck_unknown_handle_and_reference_only_are_rejected() -> TestResult<()> {
    let Some(app) = App::new("deckmd-reject").await? else {
        return Ok(());
    };
    let owner = &app.env.owner_token;
    let chat = app.create_chat(owner, "Rejected decks").await?;
    let file = app.upload(owner, "Inspiration.png").await?;
    app.stub.enqueue_text("stored")?;
    app.turn(
        owner,
        chat,
        json!({"content": "remember", "attachmentIds": [file]}),
    )
    .await?;
    drain_asset_jobs(&app.env, app.env.tenant).await?;
    let asset = app.asset_id_for_attachment(file).await?;

    let bad = json!({
        "title": "Bad deck",
        "themeId": "default",
        "aspectRatio": "16:9",
        "slides": [{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null,
                    "visual":{"ref":"asset:a99","alt":"Missing"}}]
    });
    app.stub.enqueue_text(&artifact_tag(
        "deck-bad",
        "deck",
        "Bad deck",
        &bad.to_string(),
    ))?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "deck with unknown handle",
            "prismIntent": {"create": {"kind": "deck"}},
        }),
    )
    .await?;
    let occ = app.occurrence(owner, chat).await?;
    let prism = Uuid::parse_str(occ["prismId"].as_str().ok_or("prism")?)?;
    let version = occ["version"].as_i64().ok_or("version")?;
    let (status, diagnostics) = app.wait_validation(owner, prism, version).await?;
    assert_eq!(status, "invalid", "{diagnostics:?}");
    assert!(
        diagnostics.iter().any(|line| line.contains("asset:a99")),
        "{diagnostics:?}"
    );
    let handles = app.version_asset_handles(owner, prism, version).await?;
    assert!(handles.is_empty(), "{handles:?}");
    let render = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{prism}/versions/{version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(render.status(), StatusCode::NOT_FOUND);

    // Reference-only selection cannot be placed by a deck visual.
    app.stub.enqueue_text("reference only")?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "keep it reference only",
            "assetSelections": [{"assetId": asset, "use": "reference_only"}],
        }),
    )
    .await?;
    app.stub.enqueue_dynamic(|body| {
        let handle = inventory_assets(body)
            .first()
            .and_then(|item| item["handle"].as_str().map(ToOwned::to_owned))
            .unwrap_or_else(|| "asset:a1".to_owned());
        let deck = json!({
            "title": "Reference deck",
            "themeId": "default",
            "aspectRatio": "16:9",
            "slides": [{"slideNumber":1,"layoutKind":"bullets","heading":"H","bullets":["a"],"speakerNotes":null,
                        "visual":{"ref":handle,"alt":"Inspiration"}}]
        });
        sse_text(&artifact_tag(
            "deck-ref",
            "deck",
            "Reference deck",
            &deck.to_string(),
        ))
    })?;
    app.turn(
        owner,
        chat,
        json!({
            "content": "put the inspiration in a deck",
            "prismIntent": {"create": {"kind": "deck"}},
        }),
    )
    .await?;
    let reg = json_expect(
        &app.app,
        Method::GET,
        &format!("/v1/chats/{chat}/prisms"),
        owner,
        None,
        StatusCode::OK,
    )
    .await?;
    let latest = reg["occurrences"]
        .as_array()
        .and_then(|rows| rows.last())
        .cloned()
        .ok_or("latest occurrence")?;
    let ref_prism = Uuid::parse_str(latest["prismId"].as_str().ok_or("ref prism")?)?;
    let ref_version = latest["version"].as_i64().ok_or("ref version")?;
    let (status, diagnostics) = app.wait_validation(owner, ref_prism, ref_version).await?;
    assert_eq!(status, "invalid", "{diagnostics:?}");
    assert!(
        diagnostics
            .iter()
            .any(|line| line.contains("reference-only") || line.contains("asset:a")),
        "{diagnostics:?}"
    );
    let ref_handles = app
        .version_asset_handles(owner, ref_prism, ref_version)
        .await?;
    assert!(ref_handles.is_empty(), "{ref_handles:?}");
    let render = call(
        &app.app,
        Method::GET,
        &format!("/v1/prisms/{ref_prism}/versions/{ref_version}/render"),
        owner,
        None,
    )
    .await?;
    assert_eq!(render.status(), StatusCode::NOT_FOUND);
    Ok(())
}
