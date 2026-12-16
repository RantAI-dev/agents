//! M03: Sola anchors, fixture hit tests, geometry and projection.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

mod common;

use agents_motion::{RenderTarget, Stills};
use serde_json::Value;

#[test]
fn sola_anchors_project_and_hit_their_layers() {
    let doc = common::fixture("motion-sola.json");
    let film = common::prepare_scene(&doc.get("scene").cloned().unwrap_or(Value::Null));
    let width = 1920.0_f64;
    let height = 1080.0_f64;
    let anchors = doc
        .get("anchors")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert_eq!(anchors.len(), 4);
    for anchor in &anchors {
        let target = anchor.get("target").cloned().unwrap_or(Value::Null);
        let kind = target.get("type").and_then(Value::as_str).unwrap_or("");
        let frame = anchor
            .get("referenceFrame")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        match kind {
            "layer" => {
                let layer_id = target
                    .get("layerId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let local = target.get("local").cloned().unwrap_or(Value::Null);
                let lu = local.get(0).and_then(Value::as_f64).unwrap_or(0.0);
                let lv = local.get(1).and_then(Value::as_f64).unwrap_or(0.0);
                let expected = target.get("stage").cloned().unwrap_or(Value::Null);
                let ex = expected.get(0).and_then(Value::as_f64).unwrap_or(0.0);
                let ey = expected.get(1).and_then(Value::as_f64).unwrap_or(0.0);
                let projected = film
                    .project(frame, layer_id, [lu, lv])
                    .unwrap_or_else(|| panic!("no projection for {layer_id}@{frame}"));
                let dx_px = (projected[0] - ex) * width;
                let dy_px = (projected[1] - ey) * height;
                assert!(
                    dx_px.abs() <= 2.0 && dy_px.abs() <= 2.0,
                    "{layer_id}@{frame} projection error {dx_px},{dy_px} pixels"
                );
                let hits = film.hit_test(frame, [ex, ey]);
                let top = hits
                    .first()
                    .unwrap_or_else(|| panic!("{layer_id}@{frame} stage point hit nothing"));
                assert_eq!(top.layer_id, layer_id, "top hit for {layer_id}@{frame}");
                let local_dx = (top.local[0] - lu).abs();
                let local_dy = (top.local[1] - lv).abs();
                assert!(
                    local_dx <= 0.005 && local_dy <= 0.005,
                    "{layer_id}@{frame} local error {local_dx},{local_dy}"
                );
                let bounds = film
                    .bounds(frame, layer_id)
                    .unwrap_or_else(|| panic!("no bounds {layer_id}@{frame}"));
                assert!(bounds.width >= 0.0 && bounds.height >= 0.0);
            }
            "frame" => {
                let hits = film.hit_test(frame, [0.5, 0.5]);
                assert!(!hits.is_empty() || frame == 359);
            }
            _ => {}
        }
    }
}

#[test]
fn hit_test_rejects_letterbox_transition_hidden_and_returns_bounds() {
    let doc = common::fixture("motion-sola.json");
    let film = common::prepare_scene(&doc.get("scene").cloned().unwrap_or(Value::Null));
    // Letterbox / outside normalized stage.
    assert!(film.hit_test(0, [-0.01, 0.5]).is_empty());
    assert!(film.hit_test(0, [0.5, 1.01]).is_empty());
    // Transition windows return no layers.
    for frame in [120, 126, 131, 240, 253] {
        assert!(
            film.hit_test(frame, [0.5, 0.5]).is_empty(),
            "transition frame {frame}"
        );
    }
    // Hidden layer (dot interval reveal_can_mask etc) is not selectable.
    let hits = film.hit_test(0, [0.5, 0.5]);
    assert!(hits.iter().all(|hit| hit.layer_id != "reveal_can_mask"));
    // Out-of-range frames have no geometry and fail render.
    assert!(film.hit_test(360, [0.5, 0.5]).is_empty());
    assert!(film.bounds(360, "reveal_bg").is_none());
    assert!(film.project(360, "reveal_bg", [0.5, 0.5]).is_none());
    assert!(film.pose(360, "reveal_bg").is_none());
    let stills = Stills::new();
    assert_eq!(
        film.render(
            360,
            &stills,
            RenderTarget {
                width: 1280,
                height: 720
            }
        )
        .map(|_| ())
        .map_err(|err| err.code()),
        Err("frame_out_of_range")
    );
    // Bounds corners are clockwise and left/top/width/height enclose them.
    let bounds = film
        .bounds(72, "reveal_can")
        .unwrap_or_else(|| panic!("missing bounds"));
    assert!(bounds.width > 0.0 && bounds.height > 0.0);
    for corner in bounds.corners {
        assert!(corner[0] >= bounds.left - 1e-6 && corner[0] <= bounds.left + bounds.width + 1e-6);
        assert!(corner[1] >= bounds.top - 1e-6 && corner[1] <= bounds.top + bounds.height + 1e-6);
    }
}
