//! Validation, scope enforcement, semantic diff and candidate digest for Motion proposals.

use std::collections::{BTreeMap, BTreeSet};

use agents_kernel::{ApiError, ErrorCode};
use agents_motion::schema::{Scene, Shot};
use agents_motion::{Operation, apply_operations, operation_fields};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::packaged_fonts;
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

fn roots_for_operation(
    plan: &ScopePlan,
    base_scene: &Scene,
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
                .filter(|thread| thread.scene_id == scene_id)
                .map(|thread| thread.root_id)
                .collect();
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
            "rootIds": affected_roots.into_iter().collect::<Vec<_>>(),
        }),
        candidate_digest: digest,
    })
}
