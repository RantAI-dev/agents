//! M11: engine failure modes fail closed with stable codes; valid controls work offline.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

mod common;

use agents_motion::{Fonts, RenderTarget, Stills, ValidateOptions, validate_scene};
use serde_json::{Value, json};

fn readable(path: &std::path::Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

#[test]
fn font_hash_mismatch_and_missing_faces_fail() {
    let root = common::repo_root().join("backend/crates/agents-motion/fonts");
    let geist = readable(&root.join("Geist.ttf"));
    let serif = readable(&root.join("SourceSerif4.ttf"));
    let mono = readable(&root.join("GeistMono.ttf"));
    let good: Vec<(&str, &[u8])> = vec![
        ("brand-sans", geist.as_slice()),
        ("brand-serif", serif.as_slice()),
        ("brand-mono", mono.as_slice()),
    ];
    assert!(Fonts::from_files(&good).is_ok(), "valid packaged control");
    let mut corrupt = geist.clone();
    if let Some(byte) = corrupt.first_mut() {
        *byte ^= 0xFF;
    }
    let bad: Vec<(&str, &[u8])> = vec![
        ("brand-sans", corrupt.as_slice()),
        ("brand-serif", serif.as_slice()),
        ("brand-mono", mono.as_slice()),
    ];
    let err = match Fonts::from_files(&bad) {
        Ok(_) => panic!("corrupt font must fail"),
        Err(err) => err,
    };
    assert_eq!(err.code(), "font_unavailable");
    let missing: Vec<(&str, &[u8])> = vec![("brand-sans", geist.as_slice())];
    let err = match Fonts::from_files(&missing) {
        Ok(_) => panic!("missing faces must fail"),
        Err(err) => err,
    };
    assert_eq!(err.code(), "font_unavailable");
}

#[test]
fn corrupt_or_missing_stills_fail_and_valid_still_renders() {
    let mut stills = Stills::new();
    let err = stills
        .insert_png("pack", b"not a png", 10, 10)
        .expect_err("corrupt png must fail");
    assert_eq!(err.code(), "asset_unavailable");
    let png = common::synthetic_png(800, 1200);
    let err = stills
        .insert_png("pack", &png, 799, 1200)
        .expect_err("wrong dimensions must fail");
    assert_eq!(err.code(), "asset_unavailable");
    assert!(stills.insert_png("pack", &png, 800, 1200).is_ok());

    let doc = common::fixture("motion-scenes-v2.json");
    let scene_value = doc["validation"][0]["scene"].clone();
    let film = common::prepare_scene(&scene_value);
    let empty = Stills::new();
    let target = RenderTarget {
        width: 960,
        height: 540,
    };
    let err = film
        .render(0, &empty, target)
        .expect_err("missing still must fail");
    assert_eq!(err.code(), "asset_unavailable");
    assert!(
        film.render(0, &stills, target).is_ok(),
        "valid offline control"
    );
}

#[test]
fn render_target_and_frame_bounds_fail_closed() {
    let sola = common::fixture("motion-sola.json");
    let film = common::prepare_scene(&sola["scene"]);
    let stills = Stills::new();
    for target in [
        RenderTarget {
            width: 8,
            height: 8,
        },
        RenderTarget {
            width: 5000,
            height: 2812,
        },
        RenderTarget {
            width: 1280,
            height: 700,
        },
        RenderTarget {
            width: 0,
            height: 0,
        },
    ] {
        let err = film
            .render(0, &stills, target)
            .expect_err("invalid target must fail");
        assert_eq!(err.code(), "invalid_render_target", "target {target:?}");
    }
    let ok = RenderTarget {
        width: 320,
        height: 180,
    };
    assert!(film.render(0, &stills, ok).is_ok());
    let err = film
        .render(360, &stills, ok)
        .expect_err("frame out of range");
    assert_eq!(err.code(), "frame_out_of_range");
    let err = film
        .draw_list(360)
        .expect_err("draw list frame out of range")
        .code()
        .to_owned();
    assert_eq!(err, "frame_out_of_range");
    assert!(film.hit_test(360, [0.5, 0.5]).is_empty());
    assert!(film.bounds(360, "reveal_bg").is_none());
    assert!(film.project(360, "reveal_bg", [0.5, 0.5]).is_none());
    assert!(film.pose(360, "reveal_bg").is_none());
}

#[test]
fn budgets_and_unknown_fields_fail_validation() {
    let sola = common::fixture("motion-sola.json");
    let mut scene: Value = sola["scene"].clone();
    let mut huge = serde_json::to_vec(&scene).unwrap_or_default();
    huge.resize(512 * 1024 + 1, b' ');
    assert_eq!(
        validate_scene(&huge, ValidateOptions { max_schema: 2 })
            .map(|_| ())
            .map_err(|err| err.code()),
        Err("scene_too_large")
    );
    scene["assets"] = json!([{
        "id": "a",
        "fileId": "f",
        "hash": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "mime": "image/png",
        "bytes": 50 * 1024 * 1024 + 1,
        "width": 10,
        "height": 10
    }]);
    let bytes = serde_json::to_vec(&scene).unwrap_or_default();
    assert_eq!(
        validate_scene(&bytes, ValidateOptions { max_schema: 2 })
            .map(|_| ())
            .map_err(|err| err.code()),
        Err("scene_too_large")
    );
    let mut unknown = sola["scene"].clone();
    unknown["script"] = json!("alert(1)");
    let bytes = serde_json::to_vec(&unknown).unwrap_or_default();
    assert_eq!(
        validate_scene(&bytes, ValidateOptions { max_schema: 2 })
            .map(|_| ())
            .map_err(|err| err.code()),
        Err("unknown_field")
    );
    let mut nested = sola["scene"].clone();
    nested["scenes"][0]["layers"][0]["onclick"] = json!("alert(1)");
    let bytes = serde_json::to_vec(&nested).unwrap_or_default();
    assert_eq!(
        validate_scene(&bytes, ValidateOptions { max_schema: 2 })
            .map(|_| ())
            .map_err(|err| err.code()),
        Err("unknown_field")
    );
    // Aggregate decoded still size is bounded even when compressed bytes are tiny.
    let mut aggregate = sola["scene"].clone();
    let asset = |index: usize| {
        json!({
            "id": format!("a{index}"),
            "fileId": "f",
            "hash": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "mime": "image/png",
            "bytes": 1,
            "width": 4000,
            "height": 4000
        })
    };
    aggregate["assets"] = json!((0..5).map(asset).collect::<Vec<_>>());
    let bytes = serde_json::to_vec(&aggregate).unwrap_or_default();
    let err = validate_scene(&bytes, ValidateOptions { max_schema: 2 })
        .expect_err("five 16 MP stills exceed the aggregate decoded budget");
    assert_eq!(err.code(), "scene_too_large");
    assert_eq!(err.path(), "/assets");
    aggregate["assets"] = json!((0..4).map(asset).collect::<Vec<_>>());
    let bytes = serde_json::to_vec(&aggregate).unwrap_or_default();
    assert!(
        validate_scene(&bytes, ValidateOptions { max_schema: 2 }).is_ok(),
        "four 16 MP stills stay within the aggregate decoded budget"
    );
    // Schema 2 is refused while maxSchema is 1 (the shipped default).
    let bytes = serde_json::to_vec(&sola["scene"]).unwrap_or_default();
    assert_eq!(
        validate_scene(&bytes, ValidateOptions { max_schema: 1 })
            .map(|_| ())
            .map_err(|err| err.code()),
        Err("schema_unsupported")
    );
    assert!(validate_scene(&bytes, ValidateOptions { max_schema: 2 }).is_ok());
}
