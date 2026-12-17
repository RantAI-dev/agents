//! N13 native side: the aggregate decoded-still and simultaneous-surface limits match the shipped
//! WebAssembly expectations (`frontend/packages/motion-engine/src/limits.test.ts`).
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "integration test asserts fixed fixture limits and fails explicitly"
)]

mod common;

use agents_motion::{Fonts, RenderTarget, Stills, ValidateOptions, validate_scene};
use serde_json::{Value, json};
use tiny_skia::Pixmap;

fn aggregate_scene(count: usize) -> Vec<u8> {
    let sola = common::fixture("motion-sola.json");
    let mut scene = sola.get("scene").cloned().unwrap_or(Value::Null);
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
    if let Some(object) = scene.as_object_mut() {
        object.insert(
            "assets".to_owned(),
            json!((0..count).map(asset).collect::<Vec<_>>()),
        );
    }
    serde_json::to_vec(&scene).unwrap_or_default()
}

#[test]
fn committed_wasm_matches_native_aggregate_limit() {
    let four = aggregate_scene(4);
    let scene = validate_scene(&four, ValidateOptions { max_schema: 2 })
        .expect("four 4000x4000 PNG declarations fit the aggregate decoded budget");
    assert_eq!(scene.assets.len(), 4);
    assert!(
        agents_motion::Film::prepare(scene, &Fonts::packaged()).is_ok(),
        "four inputs reach the prepared film"
    );

    let five = aggregate_scene(5);
    let err = validate_scene(&five, ValidateOptions { max_schema: 2 })
        .expect_err("five 4000x4000 PNG declarations exceed the aggregate decoded budget");
    assert_eq!(err.code(), "scene_too_large");
    assert_eq!(err.path(), "/assets");
}

fn surface_scene() -> Value {
    let mut layers: Vec<Value> = Vec::new();
    for index in 0..6 {
        let mut group = json!({
            "id": format!("g{index}"),
            "type": "group",
            "name": format!("G{index}"),
            "z": index,
            "inFrame": 0,
            "outFrameExclusive": 45,
            "box": [0, 0, 1920, 1080],
            "keys": {"blur": [{"frame": 0, "value": 1.0, "ease": "linear"}]}
        });
        if index > 0
            && let Some(object) = group.as_object_mut()
        {
            object.insert("parent".to_owned(), json!(format!("g{}", index - 1)));
        }
        layers.push(group);
    }
    layers.push(json!({
        "id": "target",
        "type": "shape",
        "name": "Target",
        "z": 10,
        "inFrame": 0,
        "outFrameExclusive": 45,
        "box": [100, 100, 400, 300],
        "shape": "rect",
        "fill": "#ff0000",
        "parent": "g5",
        "mask": {"layer": "source", "mode": "alpha"},
        "shadow": {"color": "#000000ff", "offsetX": 1.0, "offsetY": 1.0, "blur": 1.0},
        "keys": {"blur": [{"frame": 0, "value": 1.0, "ease": "linear"}]}
    }));
    layers.push(json!({
        "id": "source",
        "type": "shape",
        "name": "Source",
        "z": 9,
        "inFrame": 0,
        "outFrameExclusive": 45,
        "box": [100, 100, 400, 300],
        "shape": "rect",
        "fill": "#00ff00",
        "parent": "g5",
        "shadow": {"color": "#000000ff", "offsetX": 1.0, "offsetY": 1.0, "blur": 1.0},
        "keys": {"blur": [{"frame": 0, "value": 1.0, "ease": "linear"}]}
    }));
    json!({
        "schema": 2,
        "width": 1920,
        "height": 1080,
        "fps": 30,
        "durationFrames": 90,
        "background": "#000000",
        "seed": 1,
        "assets": [{
            "id": "a0",
            "fileId": "f",
            "hash": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "mime": "image/png",
            "bytes": 1,
            "width": 2000,
            "height": 2000
        }],
        "scenes": [
            {
                "id": "first",
                "name": "First",
                "startFrame": 0,
                "durationFrames": 45,
                "layers": []
            },
            {
                "id": "second",
                "name": "Second",
                "startFrame": 45,
                "durationFrames": 45,
                "transition": {"type": "fade", "durationFrames": 10},
                "layers": layers
            }
        ]
    })
}

#[test]
fn simultaneous_surface_cap_matches_between_targets() {
    let bytes = serde_json::to_vec(&surface_scene()).unwrap_or_default();
    let scene = validate_scene(&bytes, ValidateOptions { max_schema: 2 })
        .expect("surface cap scene is valid");
    let film = agents_motion::Film::prepare(scene, &Fonts::packaged())
        .expect("surface cap scene prepares");
    let mut stills = Stills::new();
    let pixmap = Pixmap::new(2000, 2000).expect("still pixmap allocated");
    let png = pixmap.encode_png().expect("still PNG encoded");
    stills
        .insert_png("a0", &png, 2000, 2000)
        .expect("declared still decoded");
    let small = film
        .render(
            45,
            &stills,
            RenderTarget {
                width: 320,
                height: 180,
            },
        )
        .expect("small control stays under the simultaneous surface budget");
    assert_eq!(small.data.len(), 320 * 180 * 4);
    let err = film
        .render(
            45,
            &stills,
            RenderTarget {
                width: 3840,
                height: 2160,
            },
        )
        .expect_err("nested transition surfaces exceed 128 million pixels");
    assert_eq!(err.code(), "invalid_render_target");
}
