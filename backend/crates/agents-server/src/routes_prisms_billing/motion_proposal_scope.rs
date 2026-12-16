//! Selected-thread scope planning, minimized model context and root loading for Motion proposals.

use std::collections::{BTreeMap, BTreeSet};

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::schema::{Layer, Scene, Shot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use super::motion_proposal_dto::MotionProposalThreadRef;

pub(crate) const MAX_PROPOSAL_THREADS: usize = 8;
pub(crate) const MAX_INSTRUCTION_CHARS: usize = 2000;
pub(crate) const PROPOSAL_TTL_HOURS: i64 = 24;

/// One selected thread as stored on the proposal row.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StoredSelectedThread {
    pub root_id: Uuid,
    pub thread_revision: i32,
    pub placement_revision: i32,
    pub mapping_state: String,
    pub anchor: Value,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub replies: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct SceneAllowance {
    pub all_layers: bool,
    pub layers: BTreeSet<String>,
    pub context_layers: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ThreadScope {
    pub root_id: Uuid,
    pub scene_id: String,
    pub all_layers: bool,
    pub layers: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ScopePlan {
    pub film: bool,
    pub scenes: BTreeMap<String, SceneAllowance>,
    pub threads: Vec<ThreadScope>,
}

fn conflict(message: &str) -> ApiError {
    ApiError::new(ErrorCode::Conflict).message(message)
}

fn invalid() -> ApiError {
    ApiError::new(ErrorCode::InvalidRequest)
}

fn internal() -> ApiError {
    ApiError::new(ErrorCode::Internal)
}

pub(crate) fn normalize_scope(raw: Option<&str>) -> Result<String, ApiError> {
    match raw.map(str::trim) {
        None | Some("") | Some("target_in_scene") => Ok("target_in_scene".to_owned()),
        Some("film") => Ok("film".to_owned()),
        Some(_) => Err(invalid()),
    }
}

fn find_shot<'a>(scene: &'a Scene, scene_id: &str) -> Option<&'a Shot> {
    scene.scenes.iter().find(|shot| shot.id == scene_id)
}

fn find_layer<'a>(shot: &'a Shot, layer_id: &str) -> Option<&'a Layer> {
    shot.layers.iter().find(|layer| layer.id == layer_id)
}

fn descendants_including_self(shot: &Shot, root_id: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if find_layer(shot, root_id).is_none() {
        return out;
    }
    out.insert(root_id.to_owned());
    let mut changed = true;
    while changed {
        changed = false;
        for layer in &shot.layers {
            if out.contains(&layer.id) {
                continue;
            }
            if layer
                .parent
                .as_deref()
                .is_some_and(|parent| out.contains(parent))
            {
                out.insert(layer.id.clone());
                changed = true;
            }
        }
    }
    out
}

fn expand_context_layers(
    shot: &Shot,
    allowed: &BTreeSet<String>,
    all_layers: bool,
) -> BTreeSet<String> {
    if all_layers {
        return shot.layers.iter().map(|layer| layer.id.clone()).collect();
    }
    let mut out = allowed.clone();
    for layer_id in allowed {
        let mut current = find_layer(shot, layer_id).and_then(|layer| layer.parent.as_deref());
        let mut guard = 0;
        while let Some(parent_id) = current {
            guard += 1;
            if guard > 16 {
                break;
            }
            out.insert(parent_id.to_owned());
            current = find_layer(shot, parent_id).and_then(|layer| layer.parent.as_deref());
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        let sources: Vec<String> = shot
            .layers
            .iter()
            .filter(|layer| out.contains(&layer.id))
            .filter_map(|layer| layer.mask.as_ref().map(|mask| mask.layer.clone()))
            .collect();
        for source in sources {
            if find_layer(shot, &source).is_some() && out.insert(source) {
                changed = true;
            }
        }
    }
    out
}

fn anchor_summary(anchor: &Value) -> Result<(String, String, Option<String>), ApiError> {
    let scene_id = anchor
        .get("sceneId")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?
        .to_owned();
    let target = anchor
        .get("target")
        .and_then(Value::as_object)
        .ok_or_else(invalid)?;
    let target_type = target
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?
        .to_owned();
    let layer_id = target
        .get("layerId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok((scene_id, target_type, layer_id))
}

fn target_for_context(anchor: &Value) -> Value {
    let Some(target) = anchor.get("target").and_then(Value::as_object) else {
        return json!({});
    };
    let mut out = serde_json::Map::new();
    if let Some(value) = target.get("type") {
        out.insert("type".to_owned(), value.clone());
    }
    if let Some(value) = target.get("layerId") {
        out.insert("layerId".to_owned(), value.clone());
    }
    if let Some(value) = target.get("local") {
        out.insert("local".to_owned(), value.clone());
    }
    if let Some(value) = target.get("stage") {
        out.insert("stage".to_owned(), value.clone());
    }
    Value::Object(out)
}

pub(crate) fn build_scope_plan(
    scene: &Scene,
    selected: &[StoredSelectedThread],
    scope: &str,
) -> Result<ScopePlan, ApiError> {
    let film = scope == "film";
    let mut plan = ScopePlan {
        film,
        scenes: BTreeMap::new(),
        threads: Vec::with_capacity(selected.len()),
    };
    for thread in selected {
        let (scene_id, target_type, layer_id) = anchor_summary(&thread.anchor)?;
        let shot = find_shot(scene, &scene_id)
            .ok_or_else(|| conflict("A selected thread is not placeable on this version."))?;
        let (all_layers, layers) = match target_type.as_str() {
            "layer" => {
                let layer_id = layer_id.filter(|id| !id.is_empty()).ok_or_else(|| {
                    conflict("A selected thread is not placeable on this version.")
                })?;
                if find_layer(shot, &layer_id).is_none() {
                    return Err(conflict(
                        "A selected thread is not placeable on this version.",
                    ));
                }
                (false, descendants_including_self(shot, &layer_id))
            }
            "point" | "frame" => (true, BTreeSet::new()),
            _ => {
                return Err(conflict(
                    "A selected thread is not placeable on this version.",
                ));
            }
        };
        plan.threads.push(ThreadScope {
            root_id: thread.root_id,
            scene_id: scene_id.clone(),
            all_layers,
            layers: layers.clone(),
        });
        let entry = plan
            .scenes
            .entry(scene_id)
            .or_insert_with(|| SceneAllowance {
                all_layers: false,
                layers: BTreeSet::new(),
                context_layers: BTreeSet::new(),
            });
        if all_layers {
            entry.all_layers = true;
        }
        entry.layers.extend(layers);
    }
    for (scene_id, allowance) in &mut plan.scenes {
        if let Some(shot) = find_shot(scene, scene_id) {
            allowance.context_layers =
                expand_context_layers(shot, &allowance.layers, allowance.all_layers);
        }
    }
    Ok(plan)
}

#[allow(
    clippy::too_many_arguments,
    reason = "context assembly needs the localized scene, selected threads, approvals and design snapshot"
)]
pub(crate) fn build_context(
    scene: &Scene,
    base_version: i32,
    selected: &[StoredSelectedThread],
    plan: &ScopePlan,
    design_snapshot: Option<&Value>,
    instruction: Option<&str>,
    scope: &str,
    allow_duration_change: bool,
    allow_asset_replacement: bool,
    allow_reparenting: bool,
) -> Result<Value, ApiError> {
    let mut shots = Vec::new();
    let mut thread_entries = Vec::with_capacity(selected.len());
    let mut asset_ids = BTreeSet::new();
    for shot in &scene.scenes {
        let allowance = plan.scenes.get(&shot.id);
        let include_layers: Option<BTreeSet<String>> = if plan.film {
            None
        } else {
            allowance.map(|allowance| allowance.context_layers.clone())
        };
        if !plan.film && allowance.is_none() {
            continue;
        }
        if let Some(ids) = &include_layers {
            for layer in &shot.layers {
                if ids.contains(&layer.id)
                    && let Some(asset) = layer.asset.as_deref()
                {
                    asset_ids.insert(asset.to_owned());
                }
            }
        } else {
            for layer in &shot.layers {
                if let Some(asset) = layer.asset.as_deref() {
                    asset_ids.insert(asset.to_owned());
                }
            }
        }
        let mut shot_value = serde_json::to_value(shot).map_err(|_| internal())?;
        if let Some(ids) = &include_layers
            && let Some(layers) = shot_value.get_mut("layers").and_then(Value::as_array_mut)
        {
            layers.retain(|layer| {
                layer
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| ids.contains(id))
            });
        }
        shots.push(shot_value);
    }
    let assets: Vec<Value> = scene
        .assets
        .iter()
        .filter(|asset| plan.film || asset_ids.contains(&asset.id))
        .filter_map(|asset| serde_json::to_value(asset).ok())
        .collect();
    for (thread, thread_scope) in selected.iter().zip(plan.threads.iter()) {
        let (scene_id, _, _) = anchor_summary(&thread.anchor)?;
        let editable_layers: Vec<String> = if thread_scope.all_layers {
            find_shot(scene, &thread_scope.scene_id)
                .map(|shot| shot.layers.iter().map(|layer| layer.id.clone()).collect())
                .unwrap_or_default()
        } else {
            thread_scope.layers.iter().cloned().collect()
        };
        thread_entries.push(json!({
            "rootId": thread.root_id,
            "threadRevision": thread.thread_revision,
            "placementRevision": thread.placement_revision,
            "mappingState": thread.mapping_state,
            "anchor": {
                "sceneId": scene_id,
                "startFrame": thread.anchor.get("startFrame").cloned().unwrap_or(Value::Null),
                "endFrameExclusive": thread.anchor.get("endFrameExclusive").cloned().unwrap_or(Value::Null),
                "referenceFrame": thread.anchor.get("referenceFrame").cloned().unwrap_or(Value::Null),
                "target": target_for_context(&thread.anchor),
            },
            "editable": {
                "sceneId": thread_scope.scene_id,
                "allLayers": thread_scope.all_layers,
                "layerIds": editable_layers,
            },
            "note": thread.note,
            "replies": thread.replies,
        }));
    }
    Ok(json!({
        "baseVersion": base_version,
        "scope": scope,
        "approvals": {
            "allowDurationChange": allow_duration_change,
            "allowAssetReplacement": allow_asset_replacement,
            "allowReparenting": allow_reparenting,
        },
        "film": {
            "schema": scene.schema,
            "width": scene.width,
            "height": scene.height,
            "fps": scene.fps,
            "durationFrames": scene.duration_frames,
            "background": scene.background,
        },
        "instruction": instruction,
        "designTokens": design_snapshot,
        "selectedThreads": thread_entries,
        "shots": shots,
        "assets": assets,
    }))
}

/// Validates the selected thread refs and loads each root's current notes, replies and placement
/// on the proposal's base version. Stale or unplaceable selections are conflicts.
pub(crate) async fn load_selected_threads(
    conn: &mut PgConnection,
    tenant_id: Uuid,
    prism_id: Uuid,
    base_version: i32,
    scene: &Scene,
    refs: &[MotionProposalThreadRef],
) -> Result<Vec<StoredSelectedThread>, ApiError> {
    let mut seen = BTreeSet::new();
    for reference in refs {
        if !seen.insert(reference.root_id) {
            return Err(invalid());
        }
    }
    let mut out = Vec::with_capacity(refs.len());
    for reference in refs {
        let root: Option<(String, Value, String, String, i32)> = sqlx::query_as(
            "SELECT anchor_kind, anchor_json, body, status, revision \
             FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND id = $3 AND parent_id IS NULL \
             FOR SHARE",
        )
        .bind(tenant_id)
        .bind(prism_id)
        .bind(reference.root_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| internal())?;
        let Some((anchor_kind, _, body, status, revision)) = root else {
            return Err(ApiError::new(ErrorCode::NotFound));
        };
        if anchor_kind != "motion" {
            return Err(invalid());
        }
        if status != "open" {
            return Err(conflict(
                "This thread is resolved. Reopen it before proposing an edit.",
            ));
        }
        if revision != reference.thread_revision {
            return Err(conflict(
                "A selected thread changed. Refresh and request a new proposal.",
            ));
        }
        if reference.placement_revision <= 0 || reference.thread_revision <= 0 {
            return Err(invalid());
        }
        let placement: Option<(Value, String, i32)> = sqlx::query_as(
            "SELECT anchor_json, mapping_state, placement_revision \
             FROM prism_comment_placements \
             WHERE tenant_id = $1 AND prism_id = $2 AND root_id = $3 AND version = $4",
        )
        .bind(tenant_id)
        .bind(prism_id)
        .bind(reference.root_id)
        .bind(base_version)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|_| internal())?;
        let Some((anchor, mapping_state, placement_revision)) = placement else {
            return Err(conflict(
                "A selected thread is not placeable on this version.",
            ));
        };
        if mapping_state == "needs_review" {
            return Err(conflict(
                "A selected thread needs review on this version. Re-pin it or deselect it.",
            ));
        }
        if placement_revision != reference.placement_revision {
            return Err(conflict(
                "A selected thread placement changed. Refresh and request a new proposal.",
            ));
        }
        let (scene_id, target_type, layer_id) = anchor_summary(&anchor)?;
        let shot = find_shot(scene, &scene_id)
            .ok_or_else(|| conflict("A selected thread is not placeable on this version."))?;
        if target_type == "layer" {
            let layer_id = layer_id
                .filter(|id| !id.is_empty())
                .ok_or_else(|| conflict("A selected thread is not placeable on this version."))?;
            if find_layer(shot, &layer_id).is_none() {
                return Err(conflict(
                    "A selected thread is not placeable on this version.",
                ));
            }
        } else if !matches!(target_type.as_str(), "point" | "frame") {
            return Err(conflict(
                "A selected thread is not placeable on this version.",
            ));
        }
        let replies: Vec<String> = sqlx::query_scalar(
            "SELECT body FROM prism_comments \
             WHERE tenant_id = $1 AND prism_id = $2 AND parent_id = $3 \
             ORDER BY created_at ASC, id ASC",
        )
        .bind(tenant_id)
        .bind(prism_id)
        .bind(reference.root_id)
        .fetch_all(&mut *conn)
        .await
        .map_err(|_| internal())?;
        out.push(StoredSelectedThread {
            root_id: reference.root_id,
            thread_revision: reference.thread_revision,
            placement_revision: reference.placement_revision,
            mapping_state,
            anchor,
            note: body,
            replies,
        });
    }
    Ok(out)
}
