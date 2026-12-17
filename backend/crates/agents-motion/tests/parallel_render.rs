//! D7: parallel frame rasterisation matches the sequential path byte for byte on every Sola frame.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

mod common;

use agents_motion::frame_pool::{render_frames_ordered, render_workers};
use agents_motion::{RenderTarget, Stills};
use serde_json::Value;

#[test]
fn sola_parallel_and_sequential_frame_hashes_are_identical() {
    let doc = common::fixture("motion-sola.json");
    let scene = doc.get("scene").cloned().unwrap_or(Value::Null);
    let film = common::prepare_scene(&scene);
    assert_eq!(film.duration_frames(), 360);
    let stills = Stills::new();
    let target = RenderTarget {
        width: 1280,
        height: 720,
    };
    let mut sequential = Vec::with_capacity(360);
    for frame in 0..360 {
        let image = film
            .render(frame, &stills, target)
            .unwrap_or_else(|err| panic!("render {frame}: {err}"));
        sequential.push(common::sha256_hex(&image.data));
    }
    let mut parallel = Vec::with_capacity(360);
    render_frames_ordered(
        &film,
        &stills,
        target,
        0..360,
        render_workers(4),
        |_frame, image| common::sha256_hex(&image.data),
        |frame, hash| {
            assert_eq!(frame, parallel.len() as u32);
            parallel.push(hash);
            true
        },
    )
    .unwrap_or_else(|err| panic!("parallel render: {err}"));
    assert_eq!(parallel.len(), 360);
    for (frame, (expected, actual)) in sequential.iter().zip(parallel.iter()).enumerate() {
        assert_eq!(actual, expected, "parallel raster hash frame {frame}");
    }
}
