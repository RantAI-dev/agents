//! Motion comment anchor validation against a stored scene.

use std::sync::OnceLock;

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::{Film, Fonts};
use agents_prism::Scene;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// Packaged faces parsed once per process; anchor validation must not rebuild them per request.
static FONTS: OnceLock<Fonts> = OnceLock::new();

fn packaged_fonts() -> &'static Fonts {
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

/// Loads the saved Motion scene for a version; rejects a non-Motion Prism or invalid scene.
pub(crate) async fn load_version_scene(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    version: i32,
) -> Result<Scene, ApiError> {
    if version <= 0 {
        return Err(invalid());
    }
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT p.kind, v.body_content \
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
    let Some((kind, body)) = row else {
        return Err(ApiError::new(ErrorCode::NotFound));
    };
    if kind != "motion" {
        return Err(invalid());
    }
    agents_prism::validate_scene(
        body.as_bytes(),
        agents_prism::ValidateOptions {
            max_schema: super::prism_save_helpers::motion_max_schema(),
        },
    )
    .map_err(|_| invalid())
}

/// Validates a wire anchor against the saved scene and returns the server-authoritative JSON.
pub(crate) fn validate_motion_anchor(scene: Scene, raw: &Value) -> Result<Value, ApiError> {
    let input: AnchorInput = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
    if input.schema != 1 {
        return Err(invalid());
    }
    let film = Film::prepare(scene, packaged_fonts()).map_err(|_| invalid())?;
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
            if !shot.layers.iter().any(|layer| layer.id == layer_id) {
                return Err(invalid());
            }
            let frame = u32::try_from(reference).map_err(|_| invalid())?;
            let pose = film.pose(frame, &layer_id).ok_or_else(invalid)?;
            if !pose.visible || pose.opacity <= 0.0 {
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
