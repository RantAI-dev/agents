//! Shared fixture helpers for engine integration tests.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    dead_code,
    reason = "shared test helpers fail explicitly and index fixed fixtures"
)]

use std::path::{Path, PathBuf};

use agents_motion::{Film, Fonts, RgbaFrame, Scene, Stills};
use serde_json::Value;
use tiny_skia::{IntSize, Pixmap};

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

pub fn fixture(name: &str) -> Value {
    let path = repo_root().join("tests/fixtures").join(name);
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or(Value::Null)
}

pub fn typed_scene(value: &Value) -> Scene {
    serde_json::from_value(value.clone()).unwrap_or_else(|err| {
        panic!("invalid typed scene: {err}");
    })
}

pub fn prepare_scene(value: &Value) -> Film {
    let scene = typed_scene(value);
    let fonts = Fonts::packaged();
    Film::prepare(scene, &fonts).unwrap_or_else(|err| panic!("prepare failed: {err}"))
}

pub fn synthetic_stills(film: &Film) -> Stills {
    let mut stills = Stills::new();
    let scene = film.scene();
    for asset in &scene.assets {
        let png = synthetic_png(asset.width, asset.height);
        stills
            .insert_png(&asset.id, &png, asset.width, asset.height)
            .unwrap_or_else(|err| panic!("insert still {}: {err}", asset.id));
    }
    stills
}

pub fn synthetic_png(width: u32, height: u32) -> Vec<u8> {
    let Some(mut pixmap) = Pixmap::new(width.max(1), height.max(1)) else {
        return Vec::new();
    };
    for (index, pixel) in pixmap
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        let x = (index % width.max(1) as usize) as u32;
        let y = (index / width.max(1) as usize) as u32;
        let r = 40u8.saturating_add(((x * 200) / width.max(1)) as u8);
        let g = 60u8.saturating_add(((y * 160) / height.max(1)) as u8);
        let b = 120u8.saturating_add((((x + y) * 80) / (width + height).max(1)) as u8);
        let [pr, pg, pb, pa] = pixel;
        *pr = r;
        *pg = g;
        *pb = b;
        *pa = 255;
    }
    pixmap.encode_png().unwrap_or_default()
}

pub fn encode_frame(frame: &RgbaFrame) -> Vec<u8> {
    let Some(size) = IntSize::from_wh(frame.width, frame.height) else {
        return Vec::new();
    };
    let Some(pixmap) = Pixmap::from_vec(frame.data.clone(), size) else {
        return Vec::new();
    };
    pixmap.encode_png().unwrap_or_default()
}

pub fn decode_png_rgba(png: &[u8]) -> Vec<u8> {
    match Pixmap::decode_png(png) {
        Ok(pixmap) => pixmap.take_demultiplied(),
        Err(_) => Vec::new(),
    }
}

pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.push(ch.to_ascii_lowercase());
        } else {
            dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    out
}

pub const SOLA_GOLDEN_FRAMES: &[u32] = &[
    0, 36, 72, 119, 120, 126, 131, 132, 159, 186, 212, 239, 240, 247, 253, 254, 300, 359,
];

pub const V2_GOLDEN_FRAMES: &[u32] = &[0, 15, 30, 59, 60, 64, 119];
