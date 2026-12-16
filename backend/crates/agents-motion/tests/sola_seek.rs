//! M02: every Sola frame in order and seeded random order, twice, identical.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

mod common;

use std::collections::BTreeMap;

use agents_motion::{RenderTarget, Stills};
use serde_json::Value;

fn golden_hashes() -> BTreeMap<u32, (String, String)> {
    let path =
        common::repo_root().join("backend/crates/agents-motion/tests/golden/sola-frames.tsv");
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let frame = parts
            .first()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(u32::MAX);
        let draw = parts.get(1).copied().unwrap_or("").to_owned();
        let raster = parts.get(2).copied().unwrap_or("").to_owned();
        out.insert(frame, (draw, raster));
    }
    out
}

fn seeded_permutation(n: u32, seed: u64) -> Vec<u32> {
    let mut values: Vec<u32> = (0..n).collect();
    let mut state = seed;
    for index in (1..values.len()).rev() {
        state = state
            .wrapping_add(0x9E37_79B9_7F4A_7C15)
            .wrapping_mul(0xBF58_476D_1CE4_E5B9);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let swap = (z % (index as u64 + 1)) as usize;
        values.swap(index, swap);
    }
    values
}

fn render_pass(order: &[u32], film: &agents_motion::Film) -> BTreeMap<u32, (String, String)> {
    let stills = Stills::new();
    let target = RenderTarget {
        width: 1280,
        height: 720,
    };
    let mut out = BTreeMap::new();
    for &frame in order {
        let shot = film
            .shot_at(frame)
            .unwrap_or_else(|| panic!("no shot at frame {frame}"));
        assert!(!shot.is_empty());
        let draw_hash = film
            .draw_list(frame)
            .unwrap_or_else(|err| panic!("draw list {frame}: {err}"))
            .sha256();
        let image = film
            .render(frame, &stills, target)
            .unwrap_or_else(|err| panic!("render {frame}: {err}"));
        let raster_hash = common::sha256_hex(&image.data);
        out.insert(frame, (draw_hash, raster_hash));
    }
    out
}

#[test]
fn sola_all_frames_order_and_seeded_random_are_identical() {
    let doc = common::fixture("motion-sola.json");
    let scene_value = doc.get("scene").cloned().unwrap_or(Value::Null);
    let film = common::prepare_scene(&scene_value);
    assert_eq!(film.duration_frames(), 360);
    // Boundary seeking checks in the fixture.
    let seek = doc
        .get("seek")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    assert!(!seek.is_empty());
    for item in &seek {
        let frame = item.get("frame").and_then(Value::as_u64).unwrap_or(0) as u32;
        let expected = item.get("sceneId").and_then(Value::as_str).unwrap_or("");
        assert_eq!(film.shot_at(frame), Some(expected), "shot at {frame}");
        let in_transition = item
            .get("inTransition")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        assert_eq!(
            film.transition_at(frame).is_some(),
            in_transition,
            "transition at {frame}"
        );
    }
    let golden = golden_hashes();
    assert_eq!(golden.len(), 360, "golden TSV must list 360 frames");
    let ordered: Vec<u32> = (0..360).collect();
    let first = render_pass(&ordered, &film);
    for frame in 0..360 {
        let actual = first
            .get(&frame)
            .unwrap_or_else(|| panic!("missing {frame}"));
        let expected = golden
            .get(&frame)
            .unwrap_or_else(|| panic!("missing golden {frame}"));
        assert_eq!(actual, expected, "native golden hash frame {frame}");
    }
    let random = seeded_permutation(360, 0x5EED_1A2B_7C4D);
    let second = render_pass(&random, &film);
    for frame in 0..360 {
        assert_eq!(
            first.get(&frame),
            second.get(&frame),
            "random-order parity frame {frame}"
        );
    }
    // The fixture boundary list is complete for the 3 shots.
    for (frame, expected) in [
        (0u32, "reveal"),
        (119, "reveal"),
        (120, "citrus"),
        (239, "citrus"),
        (240, "endcard"),
        (359, "endcard"),
    ] {
        assert_eq!(film.shot_at(frame), Some(expected));
    }
}
