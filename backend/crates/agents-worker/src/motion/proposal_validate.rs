//! Validation, scope enforcement, semantic diff and candidate digest for Motion proposals.

use std::collections::{BTreeMap, BTreeSet};

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::schema::{Scene, Shot};
use agents_motion::{Operation, apply_operations, operation_fields};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::packaged_fonts;
use super::proposal_impact::{derive_impact, validate_impact_scope, verify_draw_hashes};
use super::proposal_scope::{ScopePlan, StoredSelectedThread};

#[derive(Debug, Clone, Copy)]
pub struct ProposalFlags {
    pub allow_duration_change: bool,
    pub allow_asset_replacement: bool,
    pub allow_reparenting: bool,
}

#[derive(Debug, Clone)]
pub struct PreparedCandidate {
    pub candidate_body: String,
    pub operations: Vec<Value>,
    pub duration_delta_frames: i32,
    pub affected_scope: Value,
    pub candidate_digest: String,
    pub affected_root_ids: Vec<Uuid>,
}

#[derive(Debug, Clone)]
pub struct CandidateError {
    pub error_code: &'static str,
    pub diagnostics: Vec<String>,
}

fn fail(error_code: &'static str, message: impl Into<String>) -> CandidateError {
    CandidateError {
        error_code,
        diagnostics: vec![message.into()],
    }
}

fn safe_identifier(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
        .take(64)
        .collect()
}

fn quoted_list(values: &[&str]) -> String {
    values
        .iter()
        .take(8)
        .map(|value| format!("\"{}\"", safe_identifier(value)))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_operation(value: &Value, index: usize) -> Result<Operation, CandidateError> {
    let Some(object) = value.as_object() else {
        return Err(fail(
            "motion_invalid",
            format!("unknown_operation \"expected_object\" at /operations/{index}"),
        ));
    };
    let Some(name) = object.get("op").and_then(Value::as_str) else {
        return Err(fail(
            "motion_invalid",
            format!("unknown_operation \"missing_op\" at /operations/{index}"),
        ));
    };
    let Some(fields) = operation_fields(name) else {
        return Err(fail(
            "motion_invalid",
            format!(
                "unknown_operation \"{}\" at /operations/{index}",
                safe_identifier(name)
            ),
        ));
    };
    let unknown: Vec<&str> = object
        .keys()
        .filter(|key| !fields.contains(&key.as_str()))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return Err(fail(
            "motion_invalid",
            format!(
                "unknown_field {} at /operations/{index}",
                quoted_list(&unknown)
            ),
        ));
    }
    let map: BTreeMap<String, Value> = object
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Ok(Operation { fields: map })
}

fn motion_error_diagnostic(err: &agents_motion::MotionError) -> String {
    match err.detail() {
        Some(detail) if !detail.is_empty() => {
            format!("{} \"{}\" at {}", err.code(), detail, err.path())
        }
        _ => format!("{} at {}", err.code(), err.path()),
    }
}

fn find_shot<'a>(scene: &'a Scene, scene_id: &str) -> Option<&'a Shot> {
    scene.scenes.iter().find(|shot| shot.id == scene_id)
}

fn layer_shot_ids(scene: &Scene, layer_id: &str) -> Vec<String> {
    scene
        .scenes
        .iter()
        .filter(|shot| shot.layers.iter().any(|layer| layer.id == layer_id))
        .map(|shot| shot.id.clone())
        .collect()
}

fn thread_matches_layer(plan: &ScopePlan, scene_id: &str, layer_id: &str) -> Vec<Uuid> {
    plan.threads
        .iter()
        .filter(|thread| {
            thread.scene_id == scene_id && (thread.all_layers || thread.layers.contains(layer_id))
        })
        .map(|thread| thread.root_id)
        .collect()
}

fn require_approval(name: &str, flags: ProposalFlags) -> Result<(), CandidateError> {
    match name {
        "setShotDuration" if !flags.allow_duration_change => Err(fail(
            "conflict",
            "approval_required: setShotDuration requires explicit approval.",
        )),
        "replaceApprovedAsset" if !flags.allow_asset_replacement => Err(fail(
            "conflict",
            "approval_required: replaceApprovedAsset requires explicit approval.",
        )),
        "setParent" if !flags.allow_reparenting => Err(fail(
            "conflict",
            "approval_required: setParent requires explicit approval.",
        )),
        _ => Ok(()),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "operation scope resolution needs the plan, base scene, flags and operation identity"
)]
fn roots_for_operation(
    plan: &ScopePlan,
    base_scene: &Scene,
    flags: ProposalFlags,
    name: &str,
    index: usize,
    scene_id: Option<&str>,
    layer_ids: &[String],
    frames: &[[i64; 2]],
) -> Result<(Vec<Uuid>, Vec<String>), CandidateError> {
    if plan.film {
        let roots: Vec<Uuid> = plan.threads.iter().map(|thread| thread.root_id).collect();
        return Ok((roots, scene_id.map(ToOwned::to_owned).into_iter().collect()));
    }
    let mut roots = BTreeSet::new();
    let mut touched_scenes = BTreeSet::new();
    match name {
        "replaceApprovedAsset" => {
            if layer_ids.is_empty() {
                return Err(fail(
                    "conflict",
                    format!("conflict: operation {index} affects no selected target."),
                ));
            }
            for layer_id in layer_ids {
                let shot_ids = layer_shot_ids(base_scene, layer_id);
                if shot_ids.is_empty() {
                    return Err(fail(
                        "conflict",
                        format!(
                            "conflict: operation {index} affects a layer outside the selected threads."
                        ),
                    ));
                }
                for shot_id in shot_ids {
                    let matched = thread_matches_layer(plan, &shot_id, layer_id);
                    if matched.is_empty() {
                        return Err(fail(
                            "conflict",
                            format!(
                                "conflict: operation {index} affects a layer outside the selected threads."
                            ),
                        ));
                    }
                    roots.extend(matched);
                    touched_scenes.insert(shot_id);
                }
            }
        }
        "setShotDuration" | "setTransition" => {
            let Some(scene_id) = scene_id else {
                return Err(fail(
                    "conflict",
                    format!("conflict: operation {index} affects no selected scene."),
                ));
            };
            let matched: Vec<Uuid> = plan
                .threads
                .iter()
                .filter(|thread| {
                    thread.scene_id == scene_id
                        && (name != "setTransition"
                            || thread.all_layers
                            || flags.allow_duration_change)
                })
                .map(|thread| thread.root_id)
                .collect();
            if matched.is_empty() && name == "setTransition" {
                return Err(fail(
                    "conflict",
                    format!(
                        "conflict: operation {index} changes a transition without explicit shot or ripple scope."
                    ),
                ));
            }
            if matched.is_empty() {
                return Err(fail(
                    "conflict",
                    format!(
                        "conflict: operation {index} affects a scene outside the selected threads."
                    ),
                ));
            }
            roots.extend(matched);
            touched_scenes.insert(scene_id.to_owned());
            if name == "setTransition" {
                let Some(shot) = find_shot(base_scene, scene_id) else {
                    return Err(fail(
                        "conflict",
                        format!(
                            "conflict: operation {index} affects a scene outside the selected threads."
                        ),
                    ));
                };
                let shot_end = shot.start_frame + shot.duration_frames;
                if frames
                    .iter()
                    .any(|[start, end]| *start < shot.start_frame || *end > shot_end)
                {
                    return Err(fail(
                        "conflict",
                        format!(
                            "conflict: operation {index} affects frames outside the selected scene."
                        ),
                    ));
                }
            }
        }
        _ => {
            let Some(scene_id) = scene_id else {
                return Err(fail(
                    "conflict",
                    format!("conflict: operation {index} affects no selected scene."),
                ));
            };
            let Some(allowance) = plan.scenes.get(scene_id) else {
                return Err(fail(
                    "conflict",
                    format!(
                        "conflict: operation {index} affects a scene outside the selected threads."
                    ),
                ));
            };
            if layer_ids.is_empty() {
                return Err(fail(
                    "conflict",
                    format!("conflict: operation {index} affects no selected target."),
                ));
            }
            for layer_id in layer_ids {
                if !allowance.all_layers && !allowance.layers.contains(layer_id) {
                    return Err(fail(
                        "conflict",
                        format!(
                            "conflict: operation {index} affects a layer outside the selected threads."
                        ),
                    ));
                }
                let matched = thread_matches_layer(plan, scene_id, layer_id);
                if matched.is_empty() {
                    return Err(fail(
                        "conflict",
                        format!(
                            "conflict: operation {index} affects a layer outside the selected threads."
                        ),
                    ));
                }
                roots.extend(matched);
            }
            if let Some(shot) = find_shot(base_scene, scene_id)
                && frames
                    .iter()
                    .any(|[start, end]| *start < 0 || end > &shot.duration_frames || start > end)
            {
                return Err(fail(
                    "conflict",
                    format!(
                        "conflict: operation {index} affects frames outside the selected scene."
                    ),
                ));
            }
            touched_scenes.insert(scene_id.to_owned());
        }
    }
    if roots.is_empty() {
        return Err(fail(
            "conflict",
            format!("conflict: operation {index} affects no selected target."),
        ));
    }
    Ok((
        roots.into_iter().collect(),
        touched_scenes.into_iter().collect(),
    ))
}

fn semantic_diff_in_scope(
    base: &Scene,
    candidate: &Scene,
    plan: &ScopePlan,
    flags: ProposalFlags,
) -> Result<(), CandidateError> {
    if plan.film {
        return Ok(());
    }
    if base.assets != candidate.assets && !flags.allow_asset_replacement {
        return Err(fail(
            "conflict",
            "conflict: replacing an asset requires explicit approval.",
        ));
    }
    if base.scenes.len() != candidate.scenes.len() {
        return Err(fail(
            "conflict",
            "conflict: the proposal changes the film structure.",
        ));
    }
    let mut shift: i64 = 0;
    for (base_shot, cand_shot) in base.scenes.iter().zip(candidate.scenes.iter()) {
        if base_shot.id != cand_shot.id {
            return Err(fail(
                "conflict",
                "conflict: the proposal changes the film structure.",
            ));
        }
        let expected_start = base_shot.start_frame + shift;
        if cand_shot.start_frame != expected_start {
            return Err(fail(
                "conflict",
                "conflict: the proposal changes timing outside the approved scope.",
            ));
        }
        let delta = cand_shot.duration_frames - base_shot.duration_frames;
        if delta != 0 {
            if !flags.allow_duration_change || !plan.scenes.contains_key(&base_shot.id) {
                return Err(fail(
                    "conflict",
                    "conflict: changing a shot duration requires explicit approval.",
                ));
            }
            shift += delta;
        }
        if base_shot.name != cand_shot.name {
            return Err(fail(
                "conflict",
                "conflict: the proposal changes a shot outside the selected scope.",
            ));
        }
        if let Some(allowance) = plan.scenes.get(&base_shot.id) {
            if base_shot.layers.len() != cand_shot.layers.len() {
                return Err(fail(
                    "conflict",
                    "conflict: the proposal changes the film structure.",
                ));
            }
            for (base_layer, cand_layer) in base_shot.layers.iter().zip(cand_shot.layers.iter()) {
                if base_layer.id != cand_layer.id {
                    return Err(fail(
                        "conflict",
                        "conflict: the proposal changes the film structure.",
                    ));
                }
                if !allowance.all_layers
                    && !allowance.layers.contains(&base_layer.id)
                    && base_layer != cand_layer
                {
                    return Err(fail(
                        "conflict",
                        "conflict: an unrelated layer changed outside the selected threads.",
                    ));
                }
            }
        } else if base_shot.transition != cand_shot.transition
            || base_shot.layers != cand_shot.layers
        {
            return Err(fail(
                "conflict",
                "conflict: a shot outside the selected threads changed.",
            ));
        }
    }
    if candidate.duration_frames != base.duration_frames + shift
        || candidate.schema != base.schema
        || candidate.width != base.width
        || candidate.height != base.height
        || candidate.fps != base.fps
        || candidate.background != base.background
        || candidate.seed != base.seed
    {
        return Err(fail(
            "conflict",
            "conflict: the proposal changes the film outside the selected scope.",
        ));
    }
    Ok(())
}

fn canonical_operations(ops: &[Operation]) -> Result<Vec<Value>, ApiError> {
    ops.iter()
        .map(|op| serde_json::to_value(&op.fields).map_err(|_| ApiError::new(ErrorCode::Internal)))
        .collect()
}

pub fn candidate_digest(
    prism_id: Uuid,
    base_version: i32,
    source_sha256: &str,
    ops: &[Operation],
    selected: &[StoredSelectedThread],
) -> Result<String, ApiError> {
    let operations = canonical_operations(ops)?;
    let mut threads: Vec<&StoredSelectedThread> = selected.iter().collect();
    threads.sort_by_key(|thread| thread.root_id);
    let thread_values: Vec<Value> = threads
        .iter()
        .map(|thread| {
            json!({
                "rootId": thread.root_id,
                "threadRevision": thread.thread_revision,
                "placementRevision": thread.placement_revision,
            })
        })
        .collect();
    let payload = json!({
        "prismId": prism_id.to_string(),
        "baseVersion": base_version,
        "sourceSha256": source_sha256,
        "operations": operations,
        "threads": thread_values,
        "engineFingerprint": agents_motion::ENGINE_FINGERPRINT,
    });
    let text = serde_json::to_string(&payload).map_err(|_| ApiError::new(ErrorCode::Internal))?;
    let digest = Sha256::digest(text.as_bytes());
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{byte:02x}"));
    }
    Ok(out)
}

pub fn check_operation_shapes(
    op_values: &[Value],
    flags: ProposalFlags,
) -> Result<(), CandidateError> {
    for (index, value) in op_values.iter().enumerate() {
        let op = parse_operation(value, index)?;
        require_approval(op.op(), flags)?;
    }
    Ok(())
}

#[allow(
    clippy::too_many_arguments,
    reason = "candidate preparation needs the base scene, selected scope, approvals, source identity and selected threads"
)]
pub fn prepare_candidate(
    base_scene: &Scene,
    op_values: &[Value],
    plan: &ScopePlan,
    flags: ProposalFlags,
    prism_id: Uuid,
    base_version: i32,
    source_sha256: &str,
    selected: &[StoredSelectedThread],
) -> Result<PreparedCandidate, CandidateError> {
    let mut ops = Vec::with_capacity(op_values.len());
    for (index, value) in op_values.iter().enumerate() {
        let op = parse_operation(value, index)?;
        require_approval(op.op(), flags)?;
        ops.push(op);
    }
    let applied = apply_operations(base_scene, &ops, packaged_fonts())
        .map_err(|err| fail("motion_invalid", motion_error_diagnostic(&err)))?;
    let mut operations_json = Vec::with_capacity(ops.len());
    let mut affected_scenes = BTreeSet::new();
    let mut affected_layers = BTreeSet::new();
    let mut affected_frames: Vec<[i64; 2]> = Vec::new();
    let mut affected_roots = BTreeSet::new();
    for ((value, op), affected) in op_values
        .iter()
        .zip(ops.iter())
        .zip(applied.affected.iter())
    {
        let (roots, scenes) = roots_for_operation(
            plan,
            base_scene,
            flags,
            op.op(),
            affected.operation,
            affected.scene_id.as_deref(),
            &affected.layer_ids,
            &affected.frames,
        )?;
        for root in &roots {
            affected_roots.insert(*root);
        }
        for scene in scenes {
            affected_scenes.insert(scene);
        }
        for layer in &affected.layer_ids {
            affected_layers.insert(layer.clone());
        }
        for frame in &affected.frames {
            if !affected_frames.contains(frame) {
                affected_frames.push(*frame);
            }
        }
        let Some(map) = value.as_object() else {
            return Err(fail(
                "motion_invalid",
                format!(
                    "unknown_operation \"expected_object\" at /operations/{}",
                    affected.operation
                ),
            ));
        };
        let mut out: Map<String, Value> = map.clone();
        out.insert("affectedFrames".to_owned(), json!(affected.frames));
        out.insert("rootIds".to_owned(), json!(roots));
        operations_json.push(Value::Object(out));
    }
    semantic_diff_in_scope(base_scene, &applied.scene, plan, flags)?;
    let impact = derive_impact(base_scene, &applied.scene);
    validate_impact_scope(base_scene, &applied.scene, plan, flags, &impact)?;
    verify_draw_hashes(base_scene, &applied.scene, plan, &impact, packaged_fonts())?;
    for (shot_id, layers) in &impact.layers {
        affected_scenes.insert(shot_id.clone());
        for layer in layers {
            affected_layers.insert(layer.clone());
        }
    }
    for shot_id in &impact.changed_transitions {
        affected_scenes.insert(shot_id.clone());
    }
    for shot_id in &impact.cross_shot_shots {
        affected_scenes.insert(shot_id.clone());
    }
    let candidate_body = serde_json::to_string(&applied.scene)
        .map_err(|_| fail("motion_invalid", "invalid candidate"))?;
    let digest = candidate_digest(prism_id, base_version, source_sha256, &ops, selected)
        .map_err(|_| fail("internal", "could not bind the candidate digest."))?;
    let duration_delta = applied.scene.duration_frames - base_scene.duration_frames;
    let duration_delta_frames = i32::try_from(duration_delta).unwrap_or(i32::MAX);
    Ok(PreparedCandidate {
        candidate_body,
        operations: operations_json,
        duration_delta_frames,
        affected_scope: json!({
            "scenes": affected_scenes.into_iter().collect::<Vec<_>>(),
            "layers": affected_layers.into_iter().collect::<Vec<_>>(),
            "frames": affected_frames,
            "rootIds": affected_roots.iter().copied().collect::<Vec<_>>(),
        }),
        candidate_digest: digest,
        affected_root_ids: affected_roots.into_iter().collect(),
    })
}

#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "unit tests use fixed fixtures and explicit failure assertions"
)]
mod tests {
    use agents_motion::{Fonts, validate_scene};
    use serde_json::{Value, json};
    use uuid::Uuid;

    use super::*;
    use crate::motion::proposal_scope::{StoredSelectedThread, build_scope_plan};

    fn scene_two_shots(with_mask: bool) -> Scene {
        let card = if with_mask {
            json!({
                "id": "card", "type": "shape", "name": "Card", "z": 2,
                "inFrame": 0, "outFrameExclusive": 30, "box": [100, 100, 200, 200],
                "shape": "rect", "fill": "#ff8a00",
                "mask": {"layer": "mask_src", "mode": "alpha"}
            })
        } else {
            json!({
                "id": "card", "type": "shape", "name": "Card", "z": 2,
                "inFrame": 0, "outFrameExclusive": 30, "box": [100, 100, 200, 200],
                "shape": "rect", "fill": "#ff8a00"
            })
        };
        let value = json!({
            "schema": 2, "width": 1920, "height": 1080, "fps": 30,
            "durationFrames": 90, "background": "#ffd382", "seed": 819, "assets": [],
            "scenes": [{
                "id": "intro", "name": "Intro", "startFrame": 0, "durationFrames": 60,
                "layers": [
                    {"id": "bg", "type": "shape", "name": "BG", "z": 0,
                     "inFrame": 0, "outFrameExclusive": 60, "box": [0, 0, 1920, 1080],
                     "shape": "rect", "fill": "#ffffff", "selectable": false},
                    {"id": "mask_src", "type": "shape", "name": "Mask", "z": 1,
                     "inFrame": 0, "outFrameExclusive": 30, "box": [100, 100, 200, 200],
                     "shape": "ellipse", "fill": "#000000"},
                    card
                ]
            }, {
                "id": "outro", "name": "Outro", "startFrame": 60, "durationFrames": 30,
                "transition": {"type": "fade", "durationFrames": 10},
                "layers": [{
                    "id": "end", "type": "shape", "name": "End", "z": 0,
                    "inFrame": 0, "outFrameExclusive": 30, "box": [100, 100, 200, 200],
                    "shape": "rect", "fill": "#ff8a00"
                }]
            }]
        });
        validate_scene(
            serde_json::to_vec(&value).unwrap_or_default().as_slice(),
            agents_motion::ValidateOptions { max_schema: 2 },
        )
        .unwrap_or_else(|err| panic!("invalid fixture: {}", err.code()))
    }

    fn thread(scene_id: &str, target_type: &str, layer_id: Option<&str>) -> StoredSelectedThread {
        let mut target = serde_json::Map::new();
        target.insert("type".to_owned(), json!(target_type));
        if let Some(id) = layer_id {
            target.insert("layerId".to_owned(), json!(id));
        }
        StoredSelectedThread {
            root_id: Uuid::now_v7(),
            thread_revision: 1,
            placement_revision: 1,
            mapping_state: "exact".to_owned(),
            anchor: json!({
                "sceneId": scene_id,
                "startFrame": 0,
                "endFrameExclusive": 1,
                "referenceFrame": 0,
                "target": Value::Object(target)
            }),
            note: String::new(),
            replies: Vec::new(),
        }
    }

    fn flags() -> ProposalFlags {
        ProposalFlags {
            allow_duration_change: false,
            allow_asset_replacement: false,
            allow_reparenting: false,
        }
    }

    fn prepare(
        base: &Scene,
        selected: &[StoredSelectedThread],
        op: Value,
    ) -> Result<PreparedCandidate, CandidateError> {
        let plan = build_scope_plan(base, selected, "target_in_scene")
            .map_err(|_| fail("conflict", "plan"))?;
        prepare_candidate(
            base,
            &[op],
            &plan,
            flags(),
            Uuid::now_v7(),
            1,
            "source",
            selected,
        )
    }

    #[test]
    fn in_layer_control_passes_and_mask_or_transition_scope_is_enforced() {
        let base = scene_two_shots(false);
        let layer_thread = thread("intro", "layer", Some("card"));
        let point_thread = thread("intro", "point", None);

        // Valid in-layer control: the selected layer stays inside its own interval.
        let ok = prepare(
            &base,
            std::slice::from_ref(&layer_thread),
            json!({"op": "replaceKeys", "sceneId": "intro", "layerId": "card",
                   "property": "rotation",
                   "keys": [{"frame": 0, "value": 5, "ease": "hold"}]}),
        )
        .unwrap_or_else(|err| panic!("in-layer control failed: {err:?}"));
        assert_eq!(ok.affected_root_ids, vec![layer_thread.root_id]);

        // A new mask source changes an unrelated layer's visibility; layer scope must refuse.
        let mask_op = json!({"op": "setMask", "sceneId": "intro", "layerId": "card",
                             "mask": {"layer": "mask_src", "mode": "alpha"}});
        let denied = prepare(&base, std::slice::from_ref(&layer_thread), mask_op.clone())
            .err()
            .unwrap_or_else(|| panic!("layer scope accepted a new mask source"));
        assert_eq!(denied.error_code, "conflict");
        assert!(denied.diagnostics[0].contains("mask"), "{denied:?}");
        // Explicit shot scope (point/frame thread) authorizes the mask.
        prepare(&base, &[point_thread], mask_op)
            .unwrap_or_else(|err| panic!("shot-scope mask denied: {err:?}"));

        // A transition on a selected shot requires shot/ripple scope, not a layer thread.
        let outro_layer = thread("outro", "layer", Some("end"));
        let transition_op = json!({"op": "setTransition", "sceneId": "outro",
                                   "transition": {"type": "slide", "direction": "left",
                                                  "durationFrames": 8}});
        let denied = prepare(
            &base,
            std::slice::from_ref(&outro_layer),
            transition_op.clone(),
        )
        .err()
        .unwrap_or_else(|| panic!("selected-shot transition accepted a layer-only thread"));
        assert_eq!(denied.error_code, "conflict");
        let outro_point = thread("outro", "point", None);
        prepare(&base, &[outro_point], transition_op)
            .unwrap_or_else(|err| panic!("shot-scope transition denied: {err:?}"));

        // An outgoing shot's last-frame change feeds the next transition and requires shot or
        // ripple scope across that boundary.
        let last_frame_op = json!({"op": "replaceKeys", "sceneId": "intro", "layerId": "bg",
                                   "property": "opacity",
                                   "keys": [{"frame": 0, "value": 1, "ease": "hold"},
                                            {"frame": 59, "value": 0, "ease": "hold"}]});
        let bg_thread = thread("intro", "layer", Some("bg"));
        let denied = prepare(
            &base,
            std::slice::from_ref(&bg_thread),
            last_frame_op.clone(),
        )
        .err()
        .unwrap_or_else(|| panic!("outgoing last-frame cross-shot change was accepted"));
        assert_eq!(denied.error_code, "conflict", "{denied:?}");
        // Positive control: explicit shot scope on both sides of the transition.
        let outro_point = thread("outro", "point", None);
        prepare(
            &base,
            &[thread("intro", "point", None), outro_point],
            last_frame_op,
        )
        .unwrap_or_else(|err| panic!("shot-scope cross-shot change denied: {err:?}"));
    }

    #[test]
    fn draw_hashes_outside_scope_are_compared_for_every_frame() {
        use crate::motion::proposal_impact::GraphImpact;
        use std::collections::{BTreeMap, BTreeSet};
        let base = scene_two_shots(false);
        let mut candidate = base.clone();
        if let Some(layer) = candidate
            .scenes
            .first_mut()
            .and_then(|shot| shot.layers.get_mut(0))
        {
            layer.fill = Some(agents_motion::schema::Paint::Color("#000000".to_owned()));
        }
        let plan = build_scope_plan(
            &base,
            &[thread("outro", "layer", Some("end"))],
            "target_in_scene",
        )
        .unwrap_or_else(|_| panic!("plan"));
        let empty = GraphImpact {
            layers: BTreeMap::new(),
            frames: BTreeMap::new(),
            new_mask_sources: BTreeSet::new(),
            changed_transitions: BTreeSet::new(),
            cross_shot_shots: BTreeSet::new(),
        };
        let denied = verify_draw_hashes(&base, &candidate, &plan, &empty, &Fonts::packaged())
            .err()
            .unwrap_or_else(|| panic!("unrelated draw hash change was accepted"));
        assert_eq!(denied.error_code, "conflict");
        // Positive control: identical frames compare equal.
        verify_draw_hashes(&base, &base, &plan, &empty, &Fonts::packaged())
            .unwrap_or_else(|err| panic!("identical draw hashes rejected: {err:?}"));
    }

    #[test]
    fn mask_source_and_group_children_are_transitively_affected() {
        let base = scene_two_shots(true);
        let impact = derive_impact(&base, &base);
        assert!(impact.layers.is_empty());
        // A changed mask source changes its masked consumer even though the consumer's struct
        // is untouched.
        let mut source_changed = base.clone();
        if let Some(source) = source_changed
            .scenes
            .first_mut()
            .and_then(|shot| shot.layers.get_mut(1))
        {
            source.fill = Some(agents_motion::schema::Paint::Color("#111111".to_owned()));
        }
        let source_impact = derive_impact(&base, &source_changed);
        let source_layers = source_impact
            .layers
            .get("intro")
            .cloned()
            .unwrap_or_default();
        assert!(source_layers.contains("mask_src"));
        assert!(
            source_layers.contains("card"),
            "mask consumer was not transitively affected: {source_layers:?}"
        );
        let mut cand = base.clone();
        if let Some(layer) = cand
            .scenes
            .first_mut()
            .and_then(|shot| shot.layers.get_mut(2))
        {
            layer.mask = None;
        }
        let impact = derive_impact(&base, &cand);
        let layers = impact.layers.get("intro").cloned().unwrap_or_default();
        assert!(layers.contains("card"));
        assert!(
            layers.contains("mask_src"),
            "removing a mask reveals its source: {layers:?}"
        );
    }
}
