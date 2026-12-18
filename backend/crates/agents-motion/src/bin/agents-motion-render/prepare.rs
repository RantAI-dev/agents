//! `prepare` profile: normalize assets/audio and render poster or one proof frame.

use std::path::Path;
use std::process::{Command, Stdio};

use agents_motion::{Film, Fonts, RenderTarget, Stills, ValidateOptions, validate_scene};

use super::{JobSpec, Profile, audio_normalize_args, still_normalize_args};

fn render_png(film: &Film, stills: &Stills, frame: u32, output: &Path) -> Result<(), String> {
    let (width, height) = Profile::Proof720
        .dimensions(
            film.scene().width.max(1) as u32,
            film.scene().height.max(1) as u32,
        )
        .ok_or_else(|| "render_input_unavailable".to_owned())?;
    let image = film
        .render(frame, stills, RenderTarget { width, height })
        .map_err(|err| err.code().to_owned())?;
    let size = tiny_skia::IntSize::from_wh(width, height)
        .ok_or_else(|| "invalid_render_target".to_owned())?;
    let pixmap =
        tiny_skia::Pixmap::from_vec(image.data, size).ok_or_else(|| "verify_failed".to_owned())?;
    let png = pixmap
        .encode_png()
        .map_err(|_| "encode_failed".to_owned())?;
    std::fs::write(output, png).map_err(|_| "verify_failed".to_owned())
}

pub(super) fn prepare_child(
    in_dir: &Path,
    out_dir: &Path,
    ffmpeg: &str,
    spec: &JobSpec,
) -> Result<(), String> {
    let _ = std::fs::create_dir_all(out_dir);
    if spec.outputs.iter().any(|name| name == "audio") {
        let source = in_dir.join("source");
        if !source.is_file() {
            return Err("render_input_unavailable".into());
        }
        let output = out_dir.join("audio.wav");
        let status = Command::new(ffmpeg)
            .args(audio_normalize_args(
                &source.to_string_lossy(),
                &output.to_string_lossy(),
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|_| "encode_failed".to_owned())?;
        if !status.success() || !output.is_file() {
            return Err("encode_failed".into());
        }
    }
    let wants_poster = spec.outputs.iter().any(|name| name == "poster.png");
    let wants_stills = spec.outputs.iter().any(|name| name == "stills");
    let frame_output = spec.frame.map(|frame| format!("frame-{frame}.png"));
    let wants_frame = frame_output
        .as_deref()
        .is_some_and(|expected| spec.outputs.iter().any(|name| name == expected));
    if !wants_poster && !wants_stills && !wants_frame {
        return Ok(());
    }
    let scene_raw = std::fs::read(in_dir.join("scene.json"))
        .map_err(|_| "render_input_unavailable".to_owned())?;
    let scene = validate_scene(&scene_raw, ValidateOptions { max_schema: 2 })
        .map_err(|_| "motion_invalid".to_owned())?;
    let fonts = Fonts::packaged();
    let film = Film::prepare(scene, &fonts).map_err(|err| err.code().to_owned())?;
    let mut stills = Stills::new();
    if wants_poster || wants_stills {
        let stills_dir = out_dir.join("stills");
        std::fs::create_dir_all(&stills_dir).map_err(|_| "verify_failed".to_owned())?;
        for asset in &film.scene().assets {
            let source = in_dir.join("sources").join(&asset.id);
            if !source.is_file() {
                return Err("asset_unavailable".into());
            }
            let output = stills_dir.join(format!("{}.png", asset.id));
            let status = Command::new(ffmpeg)
                .args(still_normalize_args(
                    &source.to_string_lossy(),
                    &output.to_string_lossy(),
                ))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .map_err(|_| "asset_unavailable".to_owned())?;
            if !status.success() {
                return Err("asset_unavailable".into());
            }
            let png = std::fs::read(&output).map_err(|_| "asset_unavailable".to_owned())?;
            stills
                .insert_png(&asset.id, &png, asset.width, asset.height)
                .map_err(|_| "asset_unavailable".to_owned())?;
        }
    } else {
        for asset in &film.scene().assets {
            let input = in_dir.join("stills").join(format!("{}.png", asset.id));
            let png = std::fs::read(&input).map_err(|_| "asset_unavailable".to_owned())?;
            stills
                .insert_png(&asset.id, &png, asset.width, asset.height)
                .map_err(|_| "asset_unavailable".to_owned())?;
        }
    }
    if wants_frame {
        let frame = spec.frame.ok_or_else(|| "invalid_request".to_owned())?;
        let name = frame_output.ok_or_else(|| "invalid_request".to_owned())?;
        if u64::from(frame) >= u64::from(film.duration_frames()) {
            return Err("frame_out_of_range".into());
        }
        render_png(&film, &stills, frame, &out_dir.join(name))?;
    }
    if wants_poster {
        render_png(&film, &stills, 0, &out_dir.join("poster.png"))?;
    }
    Ok(())
}

/// Decodes one untrusted JPEG/WebP upload to PNG without applying orientation; the supervisor
/// applies the recorded EXIF orientation after this bounded decode.
fn image_normalize_args(input: &str, output: &str) -> Vec<String> {
    vec![
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-noautorotate",
        "-i",
        input,
        "-frames:v",
        "1",
        "-map_metadata",
        "-1",
        "-vf",
        "format=rgba",
        "-c:v",
        "png",
        "-f",
        "image2",
        output,
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect()
}

pub(super) fn normalize_child(
    in_dir: &Path,
    out_dir: &Path,
    ffmpeg: &str,
    spec: &JobSpec,
) -> Result<(), String> {
    let _ = std::fs::create_dir_all(out_dir);
    if !spec.outputs.iter().any(|name| name == "normalized.png") {
        return Err("invalid_request".into());
    }
    let source = in_dir.join("source");
    if !source.is_file() {
        return Err("render_input_unavailable".into());
    }
    let output = out_dir.join("normalized.png");
    let status = Command::new(ffmpeg)
        .args(image_normalize_args(
            &source.to_string_lossy(),
            &output.to_string_lossy(),
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| "decode_failed".to_owned())?;
    if !status.success() || !output.is_file() {
        return Err("decode_failed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::expect_used,
        clippy::panic,
        reason = "unit tests assert fixed local PNG fixtures"
    )]
    use super::*;
    use serde_json::json;

    fn scene_bytes() -> Vec<u8> {
        let scene = json!({
            "schema": 1, "width": 1920, "height": 1080, "fps": 30,
            "durationFrames": 360, "background": "#102030", "seed": 7, "assets": [],
            "scenes": [{
                "id": "reveal", "name": "Reveal", "startFrame": 0, "durationFrames": 360,
                "layers": [{
                    "id": "dot", "type": "shape", "name": "Dot", "z": 1,
                    "inFrame": 0, "outFrameExclusive": 360,
                    "box": [100, 100, 120, 120], "shape": "ellipse", "fill": "#ff8a00",
                    "keys": {
                        "translateX": [
                            {"frame": 0, "value": 0.0, "ease": "linear"},
                            {"frame": 359, "value": 1200.0, "ease": "linear"}
                        ]
                    }
                }]
            }]
        });
        serde_json::to_vec(&scene).expect("scene json")
    }

    #[test]
    fn frame_output_renders_exact_requested_frame_without_assets_or_ffmpeg() {
        let root =
            std::env::temp_dir().join(format!("motion-render-frame-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("root");
        std::fs::write(root.join("scene.json"), scene_bytes()).expect("scene");
        let spec = JobSpec {
            profile: Profile::Prepare,
            start: 0,
            end: 1,
            audio: false,
            outputs: vec!["frame-72.png".to_owned()],
            frame: Some(72),
        };
        prepare_child(&root, &root, "ffmpeg-should-not-run", &spec).expect("frame render");
        let png = std::fs::read(root.join("frame-72.png")).expect("frame png");
        let pixmap = tiny_skia::Pixmap::decode_png(&png).expect("decodable png");
        assert_eq!((pixmap.width(), pixmap.height()), (1280, 720));
        let scene =
            validate_scene(&scene_bytes(), ValidateOptions { max_schema: 2 }).expect("scene valid");
        let fonts = Fonts::packaged();
        let film = Film::prepare(scene, &fonts).expect("film");
        let expected = film
            .render(
                72,
                &Stills::new(),
                RenderTarget {
                    width: 1280,
                    height: 720,
                },
            )
            .expect("engine render");
        assert_eq!(pixmap.data(), expected.data.as_slice());
        let frame0 = film
            .render(
                0,
                &Stills::new(),
                RenderTarget {
                    width: 1280,
                    height: 720,
                },
            )
            .expect("frame0");
        assert_ne!(
            pixmap.data(),
            frame0.data.as_slice(),
            "must not relabel poster"
        );
        assert_eq!(
            prepare_child(
                &root,
                &root,
                "ffmpeg-should-not-run",
                &JobSpec {
                    frame: Some(360),
                    outputs: vec!["frame-360.png".to_owned()],
                    ..spec
                }
            )
            .err()
            .as_deref(),
            Some("frame_out_of_range")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
