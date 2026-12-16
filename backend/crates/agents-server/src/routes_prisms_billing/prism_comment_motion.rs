//! Motion comment anchor validation against a stored scene, with a bounded prepared-film cache.

use std::sync::{Arc, OnceLock};

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::{Film, Fonts};
use agents_prism::Scene;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::AppState;

/// Packaged faces parsed once per process; anchor validation must not rebuild them per request.
static FONTS: OnceLock<Fonts> = OnceLock::new();

pub(crate) const FILM_CACHE_CAPACITY: usize = 32;

pub(crate) fn packaged_fonts() -> &'static Fonts {
    FONTS.get_or_init(Fonts::packaged)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AnchorInput {
    schema: i64,
    scene_id: String,
    start_frame: i64,
    end_frame_exclusive: i64,
    #[serde(default)]
    reference_frame: Option<i64>,
    scene_offset_frames: i64,
    fps: i64,
    target: TargetInput,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TargetInput {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    layer_id: Option<String>,
    #[serde(default)]
    local: Option<[f64; 2]>,
    #[serde(default)]
    stage: Option<[f64; 2]>,
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn valid_coords(pair: [f64; 2]) -> bool {
    pair.iter()
        .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
}

fn cached_film(state: &AppState, key: &str) -> Option<Arc<Film>> {
    let mut guard = state.motion_film_cache.lock().ok()?;
    let position = guard.iter().position(|(cached, _)| cached == key)?;
    let entry = guard.remove(position);
    let film = Arc::clone(&entry.1);
    guard.insert(0, entry);
    Some(film)
}

fn cache_film(state: &AppState, key: String, film: Arc<Film>) {
    let Ok(mut guard) = state.motion_film_cache.lock() else {
        return;
    };
    if let Some(position) = guard.iter().position(|(cached, _)| *cached == key) {
        guard.remove(position);
    }
    if guard.len() >= FILM_CACHE_CAPACITY {
        guard.pop();
    }
    guard.insert(0, (key, film));
}

/// Loads and prepares the saved Motion scene for a version; a non-Motion or invalid scene is
/// rejected. Prepared films are cached under the version's build key (bounded LRU).
pub(crate) async fn load_version_film(
    state: &AppState,
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Arc<Film>, ApiError> {
    if version <= 0 {
        return Err(invalid());
    }
    let row: Option<(String, String, Option<Value>)> = sqlx::query_as(
        "SELECT p.kind, v.body_content, v.design_snapshot_json \
         FROM prisms p \
         JOIN prism_versions v \
           ON v.tenant_id = p.tenant_id AND v.prism_id = p.id AND v.version = $3 \
         WHERE p.tenant_id = $1 AND p.id = $2 AND p.deleted_at IS NULL",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let Some((kind, body, design_snapshot)) = row else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    if kind != "motion" {
        return Err(invalid());
    }
    let scene: Scene = agents_prism::validate_scene(
        body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: super::prism_save_helpers::motion_max_schema(),
        },
    )
    .map_err(|_| invalid())?;
    let still_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT asset_id, sha256 FROM prism_motion_stills \
         WHERE tenant_id = $1 AND prism_id = $2 AND version = $3",
    )
    .bind(tenant_id)
    .bind(prism_id)
    .bind(version)
    .fetch_all(&mut *conn)
    .await
    .map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let still_hashes: std::collections::BTreeMap<String, String> = still_rows.into_iter().collect();
    let build_key = agents_prism::scene_build_key(
        &scene,
        body.as_bytes(),
        &still_hashes,
        design_snapshot.as_ref(),
    );
    if let Some(cached) = cached_film(state, &build_key) {
        return Ok(cached);
    }
    let film = Film::prepare(scene, packaged_fonts()).map_err(|_| invalid())?;
    let film = Arc::new(film);
    cache_film(state, build_key, Arc::clone(&film));
    Ok(film)
}

fn layer_in_shot<'a>(
    shot: &'a agents_motion::schema::Shot,
    layer_id: &str,
) -> Option<&'a agents_motion::schema::Layer> {
    shot.layers.iter().find(|layer| layer.id == layer_id)
}

fn effective_target_id(
    shot: &agents_motion::schema::Shot,
    layer: &agents_motion::schema::Layer,
) -> String {
    let mut reported = layer.id.clone();
    let mut current = layer.parent.as_deref();
    let mut guard = 0;
    while let Some(parent_id) = current {
        guard += 1;
        if guard > 16 {
            break;
        }
        let Some(parent) = layer_in_shot(shot, parent_id) else {
            break;
        };
        if parent.layer_type == "group" && parent.selects_group() {
            reported = parent.id.clone();
        }
        current = parent.parent.as_deref();
    }
    reported
}

/// Validates a wire anchor against the saved film and returns the server-authoritative JSON.
pub(crate) fn validate_motion_anchor(film: &Film, raw: &Value) -> Result<Value, ApiError> {
    let input: AnchorInput = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
    if input.schema != 1 {
        return Err(invalid());
    }
    let scene = film.scene();
    let start = input.start_frame;
    let reference = input.reference_frame.unwrap_or(start);
    let end = input.end_frame_exclusive;
    if start < 0 || reference < start || reference >= end || end > scene.duration_frames {
        return Err(invalid());
    }
    let shot = scene
        .scenes
        .iter()
        .find(|shot| start >= shot.start_frame && start < shot.start_frame + shot.duration_frames)
        .ok_or_else(invalid)?;
    let shot_end = shot.start_frame + shot.duration_frames;
    if reference < shot.start_frame || reference >= shot_end || end > shot_end {
        return Err(invalid());
    }
    if input.scene_id != shot.id
        || input.scene_offset_frames != reference - shot.start_frame
        || input.fps != scene.fps
    {
        return Err(invalid());
    }

    let target = match input.target.kind.as_str() {
        "layer" => {
            let layer_id = input
                .target
                .layer_id
                .filter(|id| !id.is_empty())
                .ok_or_else(invalid)?;
            let local = input.target.local.ok_or_else(invalid)?;
            let stage = input.target.stage.ok_or_else(invalid)?;
            if !valid_coords(local) || !valid_coords(stage) {
                return Err(invalid());
            }
            let layer = layer_in_shot(shot, &layer_id).ok_or_else(invalid)?;
            // A group is a target only when it selects as one unit; non-selectable layers are
            // decoration and cannot anchor a pin. A descendant of a select:"group" group resolves
            // to that group, so it cannot be named as its own stable target.
            if layer.layer_type == "group" {
                if !layer.selects_group() {
                    return Err(invalid());
                }
            } else if !layer.is_selectable() {
                return Err(invalid());
            }
            if effective_target_id(shot, layer) != layer_id {
                return Err(invalid());
            }
            let frame = u32::try_from(reference).map_err(|_| invalid())?;
            if film.transition_at(frame).is_some() {
                return Err(invalid());
            }
            let pose = film.pose(frame, &layer_id).ok_or_else(invalid)?;
            if !pose.visible || pose.effective_opacity <= 0.0 {
                return Err(invalid());
            }
            let computed = film.project(frame, &layer_id, local).ok_or_else(invalid)?;
            if !computed.iter().all(|value| value.is_finite()) {
                return Err(invalid());
            }
            let dx = (stage[0] - computed[0]) * scene.width as f64;
            let dy = (stage[1] - computed[1]) * scene.height as f64;
            if dx * dx + dy * dy > 4.0 + 1e-9 {
                return Err(invalid());
            }
            let clamped = [computed[0].clamp(0.0, 1.0), computed[1].clamp(0.0, 1.0)];
            json!({
                "type": "layer",
                "layerId": layer_id,
                "local": local,
                "stage": clamped,
            })
        }
        "point" => {
            if input.target.layer_id.is_some() || input.target.local.is_some() {
                return Err(invalid());
            }
            let stage = input.target.stage.ok_or_else(invalid)?;
            if !valid_coords(stage) {
                return Err(invalid());
            }
            json!({ "type": "point", "stage": stage })
        }
        "frame" => {
            if input.target.layer_id.is_some()
                || input.target.local.is_some()
                || input.target.stage.is_some()
            {
                return Err(invalid());
            }
            json!({ "type": "frame" })
        }
        _ => return Err(invalid()),
    };

    Ok(json!({
        "schema": 1,
        "sceneId": shot.id,
        "startFrame": start,
        "endFrameExclusive": end,
        "referenceFrame": reference,
        "sceneOffsetFrames": reference - shot.start_frame,
        "fps": scene.fps,
        "target": target,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn film() -> Result<Arc<Film>, Box<dyn std::error::Error>> {
        let body = r##"{"schema":1,"width":1920,"height":1080,"fps":30,"durationFrames":90,"background":"#ffd382","seed":819,"assets":[],"scenes":[{"id":"reveal","name":"Reveal","startFrame":0,"durationFrames":90,"layers":[{"id":"dot","type":"shape","name":"Dot","z":1,"inFrame":0,"outFrameExclusive":90,"box":[100,100,120,120],"shape":"ellipse","fill":"#ff8a00"}]}]}"##;
        let scene = agents_prism::validate_scene(
            body.as_bytes(),
            agents_prism::ValidateOptions { max_schema: 1 },
        )?;
        Ok(Arc::new(Film::prepare(scene, packaged_fonts())?))
    }

    #[test]
    fn anchor_validation_film_cache_is_bounded() -> Result<(), Box<dyn std::error::Error>> {
        let state = AppState::default();
        let film = film()?;
        for index in 0..(FILM_CACHE_CAPACITY + 4) {
            cache_film(&state, format!("key-{index}"), Arc::clone(&film));
        }
        let lock = state.motion_film_cache.lock();
        assert!(lock.is_ok());
        if let Ok(guard) = lock {
            assert_eq!(guard.len(), FILM_CACHE_CAPACITY);
            assert!(guard.iter().any(|(key, _)| key == "key-35"));
            assert!(!guard.iter().any(|(key, _)| key == "key-0"));
        }
        Ok(())
    }
}
