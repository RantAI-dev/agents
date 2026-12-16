//! E03: golden frames, `sola-frames.tsv` and the manifest fingerprint guard.
#![allow(
    clippy::panic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test assertions index fixed fixture arrays and fail explicitly"
)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agents_motion::{
    COSMIC_TEXT_VERSION, ENGINE_FINGERPRINT, RenderTarget, TINY_SKIA_VERSION, font_manifest_hash,
};
use serde_json::{Value, json};

use common::{
    SOLA_GOLDEN_FRAMES, V2_GOLDEN_FRAMES, decode_png_rgba, encode_frame, fixture, prepare_scene,
    slugify, synthetic_stills,
};

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn manifest_value() -> Value {
    json!({
        "engineFingerprint": ENGINE_FINGERPRINT,
        "tinySkia": TINY_SKIA_VERSION,
        "cosmicText": COSMIC_TEXT_VERSION,
        "fontManifestHash": font_manifest_hash(),
    })
}

fn sola_scene() -> Value {
    fixture("motion-sola.json")
        .get("scene")
        .cloned()
        .unwrap_or(Value::Null)
}

fn valid_v2_scenes() -> Vec<(String, Value)> {
    let doc = fixture("motion-scenes-v2.json");
    doc.get("validation")
        .and_then(Value::as_array)
        .map(|cases| {
            cases
                .iter()
                .filter(|case| case.get("valid").and_then(Value::as_bool) == Some(true))
                .filter_map(|case| {
                    Some((
                        case.get("name")?.as_str()?.to_owned(),
                        case.get("scene")?.clone(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn write_named_png(path: &Path, png: &[u8]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, png);
}

fn generate(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let film = prepare_scene(&sola_scene());
    let stills = agents_motion::Stills::new();
    let mut tsv = String::new();
    for frame in 0..film.duration_frames() {
        let draw_hash = film
            .draw_list(frame)
            .unwrap_or_else(|err| panic!("draw list {frame}: {err}"))
            .sha256();
        let image = film
            .render(
                frame,
                &stills,
                RenderTarget {
                    width: 1280,
                    height: 720,
                },
            )
            .unwrap_or_else(|err| panic!("render {frame}: {err}"));
        let raster_hash = common::sha256_hex(&image.data);
        tsv.push_str(&format!("{frame}\t{draw_hash}\t{raster_hash}\n"));
        if SOLA_GOLDEN_FRAMES.contains(&frame) {
            let png = encode_frame(&image);
            write_named_png(&dir.join(format!("sola-f{frame:03}.png")), &png);
        }
    }
    let _ = std::fs::write(dir.join("sola-frames.tsv"), tsv);
    for (name, scene) in valid_v2_scenes() {
        let film = prepare_scene(&scene);
        let stills = synthetic_stills(&film);
        let slug = slugify(&name);
        for frame in V2_GOLDEN_FRAMES {
            if *frame >= film.duration_frames() {
                continue;
            }
            let image = film
                .render(
                    *frame,
                    &stills,
                    RenderTarget {
                        width: 960,
                        height: 540,
                    },
                )
                .unwrap_or_else(|err| panic!("render {name}@{frame}: {err}"));
            let png = encode_frame(&image);
            write_named_png(&dir.join(format!("v2-{slug}-f{frame:03}.png")), &png);
        }
    }
    let manifest = serde_json::to_string_pretty(&manifest_value()).unwrap_or_default();
    let _ = std::fs::write(dir.join("manifest.json"), format!("{manifest}\n"));
}

fn read_manifest(dir: &Path) -> Value {
    let raw = std::fs::read_to_string(dir.join("manifest.json")).unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or(Value::Null)
}

fn assert_png_matches(path: &Path, image: &agents_motion::RgbaFrame) {
    let stored = std::fs::read(path)
        .unwrap_or_else(|err| panic!("missing golden {}: {err}", path.display()));
    let decoded = decode_png_rgba(&stored);
    assert_eq!(
        decoded,
        image.data,
        "golden pixel mismatch for {}",
        path.display()
    );
}

#[test]
fn golden_frames_and_manifest() {
    let dir = golden_dir();
    let update = std::env::var("UPDATE_GOLDEN").ok().as_deref() == Some("1");
    let expected_manifest = manifest_value();
    let existing = read_manifest(&dir);
    let same_fingerprint =
        existing.get("engineFingerprint").and_then(Value::as_str) == Some(ENGINE_FINGERPRINT);
    if update {
        assert!(
            !same_fingerprint,
            "golden rewrite refused: manifest fingerprint already equals {ENGINE_FINGERPRINT}"
        );
        generate(&dir);
        return;
    }
    assert_eq!(existing, expected_manifest, "manifest mismatch");
    assert!(
        dir.join("sola-frames.tsv").is_file(),
        "missing sola-frames.tsv"
    );
    // Parse the 360-row TSV so every frame has two lowercase hex hashes.
    let tsv = std::fs::read_to_string(dir.join("sola-frames.tsv")).unwrap_or_default();
    let rows: Vec<&str> = tsv.lines().collect();
    assert_eq!(rows.len(), 360, "sola-frames.tsv must have 360 rows");
    let mut hashes: BTreeMap<u32, (String, String)> = BTreeMap::new();
    for row in rows {
        let parts: Vec<&str> = row.split('\t').collect();
        assert_eq!(parts.len(), 3, "bad TSV row: {row}");
        let frame: u32 = parts
            .first()
            .and_then(|v| v.parse().ok())
            .unwrap_or(u32::MAX);
        let draw = parts.get(1).copied().unwrap_or("").to_owned();
        let raster = parts.get(2).copied().unwrap_or("").to_owned();
        assert_eq!(draw.len(), 64, "draw hash length frame {frame}");
        assert_eq!(raster.len(), 64, "raster hash length frame {frame}");
        hashes.insert(frame, (draw, raster));
    }
    assert_eq!(hashes.len(), 360);
    let film = prepare_scene(&sola_scene());
    let stills = agents_motion::Stills::new();
    for frame in SOLA_GOLDEN_FRAMES {
        let image = film
            .render(
                *frame,
                &stills,
                RenderTarget {
                    width: 1280,
                    height: 720,
                },
            )
            .unwrap_or_else(|err| panic!("render {frame}: {err}"));
        let (draw_expected, raster_expected) = hashes
            .get(frame)
            .unwrap_or_else(|| panic!("missing TSV row {frame}"));
        assert_eq!(
            &film
                .draw_list(*frame)
                .unwrap_or_else(|err| panic!("draw list {frame}: {err}"))
                .sha256(),
            draw_expected,
            "golden draw-list hash frame {frame}"
        );
        assert_eq!(
            &common::sha256_hex(&image.data),
            raster_expected,
            "golden raster hash frame {frame}"
        );
        assert_png_matches(&dir.join(format!("sola-f{frame:03}.png")), &image);
    }
    for (name, scene) in valid_v2_scenes() {
        let film = prepare_scene(&scene);
        let stills = synthetic_stills(&film);
        let slug = slugify(&name);
        for frame in V2_GOLDEN_FRAMES {
            if *frame >= film.duration_frames() {
                continue;
            }
            let image = film
                .render(
                    *frame,
                    &stills,
                    RenderTarget {
                        width: 960,
                        height: 540,
                    },
                )
                .unwrap_or_else(|err| panic!("render {name}@{frame}: {err}"));
            assert_png_matches(&dir.join(format!("v2-{slug}-f{frame:03}.png")), &image);
        }
    }
}
