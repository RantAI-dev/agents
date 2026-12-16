//! WebAssembly bindings for `agents-motion` (§7.2).

#![allow(
    unsafe_code,
    reason = "wasm-bindgen expands generated unsafe glue in this crate only"
)]

use agents_motion::{
    ENGINE_FINGERPRINT, Film, Fonts, RenderTarget, Stills, ValidateOptions, detmath,
    font_manifest_hash, validate_scene,
};
use serde_json::json;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = "export function __motion_read_u8(value) { return Array.from(value); }")]
extern "C" {
    #[wasm_bindgen(js_name = "__motion_read_u8", catch)]
    fn motion_read_u8(value: JsValue) -> Result<Vec<u8>, JsValue>;
}

fn json_error(code: &str, path: &str) -> JsError {
    JsError::new(&json!({"code": code, "path": path}).to_string())
}

fn motion_error(err: &agents_motion::MotionError) -> JsError {
    json_error(err.code(), err.path())
}

fn engine_error(err: &agents_motion::EngineError) -> JsError {
    json_error(err.code(), "")
}

/// `ENGINE_FINGERPRINT`.
#[wasm_bindgen(js_name = engineFingerprint)]
#[must_use]
pub fn engine_fingerprint() -> String {
    ENGINE_FINGERPRINT.to_owned()
}

/// SHA-256 of the packaged `fonts.json`; with the fingerprint it tells a stale web build apart.
#[wasm_bindgen(js_name = fontManifestHash)]
#[must_use]
pub fn font_manifest_hash_js() -> String {
    font_manifest_hash()
}

/// One `detmath` function by name, so E02 can compare the WebAssembly build with the reference table.
///
/// # Errors
/// Throws `{"code":"unknown_function","path":""}` for a name outside the table's five.
#[wasm_bindgen(js_name = detmath)]
pub fn detmath_js(kind: &str, x: f64) -> Result<f64, JsError> {
    match kind {
        "sin" => Ok(detmath::sin(x)),
        "cos" => Ok(detmath::cos(x)),
        "exp" => Ok(detmath::exp(x)),
        "sin_deg" => Ok(detmath::sin_deg(x)),
        "cos_deg" => Ok(detmath::cos_deg(x)),
        _ => Err(json_error("unknown_function", "")),
    }
}

/// One easing segment at normalized time `t` (§11.10), for the E01 `ease` cases.
///
/// # Errors
/// Throws `{"code":"invalid_ease","path":""}` when `ease_json` is not an ease.
#[wasm_bindgen(js_name = evalEase)]
pub fn eval_ease_js(ease_json: &str, t: f64, segment_frames: i32) -> Result<f64, JsError> {
    let ease: agents_motion::schema::Ease =
        serde_json::from_str(ease_json).map_err(|_| json_error("invalid_ease", ""))?;
    Ok(agents_motion::ease::eval_ease(
        &ease,
        t,
        i64::from(segment_frames),
    ))
}

/// Packaged face bytes verified against `fonts.json`.
#[wasm_bindgen]
pub struct MotionFonts {
    fonts: Fonts,
}

#[wasm_bindgen]
impl MotionFonts {
    /// Build a verified font set from `names` and `files`.
    ///
    /// # Errors
    /// Throws `{"code":"font_unavailable","path":""}` on a hash mismatch.
    #[wasm_bindgen(js_name = fromFiles)]
    pub fn from_files(names: Vec<String>, files: Vec<JsValue>) -> Result<MotionFonts, JsError> {
        if names.len() != files.len() {
            return Err(json_error("font_unavailable", ""));
        }
        let mut owned: Vec<(String, Vec<u8>)> = Vec::with_capacity(names.len());
        for (name, file) in names.into_iter().zip(files) {
            let bytes = motion_read_u8(file).map_err(|_| json_error("font_unavailable", ""))?;
            owned.push((name, bytes));
        }
        let pairs: Vec<(&str, &[u8])> = owned
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let fonts = Fonts::from_files(&pairs).map_err(|err| engine_error(&err))?;
        Ok(MotionFonts { fonts })
    }
}

#[wasm_bindgen]
pub struct MotionFilm {
    film: Film,
    stills: Stills,
}

#[wasm_bindgen]
impl MotionFilm {
    /// Validate a scene, prepare its text layout and return a film.
    ///
    /// # Errors
    /// Throws a JSON `MotionError` or `EngineError`.
    pub fn load(
        scene_json: &str,
        max_schema: u8,
        fonts: &MotionFonts,
    ) -> Result<MotionFilm, JsError> {
        let scene = validate_scene(scene_json.as_bytes(), ValidateOptions { max_schema })
            .map_err(|err| motion_error(&err))?;
        let film = Film::prepare(scene, &fonts.fonts).map_err(|err| engine_error(&err))?;
        Ok(MotionFilm {
            film,
            stills: Stills::new(),
        })
    }

    /// Total duration in frames.
    #[wasm_bindgen(getter = durationFrames)]
    #[must_use]
    pub fn duration_frames(&self) -> u32 {
        self.film.duration_frames()
    }

    /// Register the decoded normalized PNG for an asset id.
    ///
    /// # Errors
    /// Throws `asset_unavailable` when the PNG is missing, invalid or the wrong size.
    #[wasm_bindgen(js_name = addStillPng)]
    pub fn add_still_png(&mut self, asset_id: &str, png: Vec<u8>) -> Result<(), JsError> {
        let asset = self
            .film
            .asset_dimensions(asset_id)
            .ok_or_else(|| json_error("asset_unavailable", ""))?;
        self.stills
            .insert_png(asset_id, &png, asset.0, asset.1)
            .map_err(|err| engine_error(&err))
    }

    /// Rasterise a frame.
    ///
    /// # Errors
    /// Throws a JSON `EngineError`.
    #[wasm_bindgen(js_name = render)]
    pub fn render(&self, frame: u32, width: u32, height: u32) -> Result<Vec<u8>, JsError> {
        let image = self
            .film
            .render(frame, &self.stills, RenderTarget { width, height })
            .map_err(|err| engine_error(&err))?;
        Ok(image.data)
    }

    /// Canonical binary draw list for a frame.
    ///
    /// # Errors
    /// Throws `frame_out_of_range`.
    #[wasm_bindgen(js_name = drawList)]
    pub fn draw_list(&self, frame: u32) -> Result<Vec<u8>, JsError> {
        self.film
            .draw_list(frame)
            .map(|list| list.encode())
            .map_err(|err| engine_error(&err))
    }

    /// Lowercase hex SHA-256 of the canonical draw list.
    ///
    /// # Errors
    /// Throws `frame_out_of_range`.
    #[wasm_bindgen(js_name = drawListHash)]
    pub fn draw_list_hash(&self, frame: u32) -> Result<String, JsError> {
        self.film
            .draw_list(frame)
            .map(|list| list.sha256())
            .map_err(|err| engine_error(&err))
    }

    /// JSON array of hits, topmost first.
    #[wasm_bindgen(js_name = hitTest)]
    #[must_use]
    pub fn hit_test(&self, frame: u32, x: f64, y: f64) -> String {
        let hits = self.film.hit_test(frame, [x, y]);
        serde_json::to_string(&hits).unwrap_or_else(|_| "[]".to_owned())
    }

    /// JSON bounds or `undefined`.
    #[wasm_bindgen(js_name = bounds)]
    #[must_use]
    pub fn bounds(&self, frame: u32, layer_id: &str) -> Option<String> {
        self.film
            .bounds(frame, layer_id)
            .and_then(|value| serde_json::to_string(&value).ok())
    }

    /// JSON `[x, y]` projection or `undefined`.
    #[wasm_bindgen(js_name = project)]
    #[must_use]
    pub fn project(&self, frame: u32, layer_id: &str, u: f64, v: f64) -> Option<String> {
        self.film
            .project(frame, layer_id, [u, v])
            .and_then(|value| serde_json::to_string(&value).ok())
    }

    /// JSON `TransitionInfo` when `frame` is inside a shot transition, else `undefined`.
    #[wasm_bindgen(js_name = transitionAt)]
    #[must_use]
    pub fn transition_at(&self, frame: u32) -> Option<String> {
        self.film
            .transition_at(frame)
            .and_then(|value| serde_json::to_string(&value).ok())
    }

    /// The id of the shot that owns `frame`, or `undefined` past the end.
    #[wasm_bindgen(js_name = shotAt)]
    #[must_use]
    pub fn shot_at(&self, frame: u32) -> Option<String> {
        self.film.shot_at(frame).map(ToOwned::to_owned)
    }

    /// JSON `Pose` or `undefined`.
    #[wasm_bindgen(js_name = pose)]
    #[must_use]
    pub fn pose(&self, frame: u32, layer_id: &str) -> Option<String> {
        self.film
            .pose(frame, layer_id)
            .and_then(|value| serde_json::to_string(&value).ok())
    }
}
