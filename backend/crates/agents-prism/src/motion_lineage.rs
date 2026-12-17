//! Explicit Motion version lineage: one durable record for each version transition (§5).
//!
//! Mapping never infers timing from a duration ratio. It reads these records: each carries the
//! per-shot frame map (old and new half-open intervals plus whether a declared `setShotDuration`
//! retimed the shot) and a tombstone for every deleted shot. A missing record, a tombstone, or an
//! undeclared retime makes the projection uncertain, never guessed.

use std::collections::{BTreeMap, BTreeSet};

use agents_motion::ValidateOptions;
use agents_motion::schema::{Scene, Shot};
use agents_motion::validate_scene;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current lineage record format. Independent of the scene schema.
pub const LINEAGE_SCHEMA: i64 = 1;

/// One version transition's durable lineage record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VersionLineage {
    pub schema: i64,
    pub from_version: i32,
    pub to_version: i32,
    /// One entry per shot identity that continues from `from_version` into `to_version`.
    pub shots: Vec<ShotLineage>,
    /// Shot identities removed by this transition. A later shot with the same ID is a new one.
    pub tombstones: Vec<ShotTombstone>,
}

/// How one continuing shot maps across a version transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShotLineage {
    pub shot_id: String,
    /// Half-open `[startFrame, endFrameExclusive)` on `from_version`.
    pub old: [i64; 2],
    /// Half-open `[startFrame, endFrameExclusive)` on `to_version`.
    pub new: [i64; 2],
    /// The shot's duration changed in this transition.
    pub retimed: bool,
    /// The retime was declared by an accepted `setShotDuration` operation.
    pub retimed_by_set_shot_duration: bool,
}

/// A shot identity deleted by this transition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShotTombstone {
    pub shot_id: String,
    /// Half-open interval the deleted shot occupied on `from_version`.
    pub old: [i64; 2],
}

impl VersionLineage {
    /// Reads one stored lineage record, rejecting malformed or non-adjacent records.
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        let lineage: Self = serde_json::from_value(value.clone()).ok()?;
        (lineage.schema == LINEAGE_SCHEMA
            && lineage.from_version > 0
            && lineage.to_version == lineage.from_version.checked_add(1)?)
        .then_some(lineage)
    }
}

/// Extracts shot IDs whose duration was explicitly declared by `setShotDuration` operations.
#[must_use]
pub fn declared_retimes_from_operations(operations: &[Value]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for operation in operations {
        let Some(fields) = operation.as_object() else {
            continue;
        };
        if fields.get("op").and_then(Value::as_str) != Some("setShotDuration") {
            continue;
        }
        if let Some(scene_id) = fields.get("sceneId").and_then(Value::as_str)
            && !scene_id.is_empty()
        {
            out.insert(scene_id.to_owned());
        }
    }
    out
}

fn interval(shot: &Shot) -> [i64; 2] {
    let end = shot.start_frame.saturating_add(shot.duration_frames);
    [shot.start_frame, end]
}

fn unique_shots(scene: &Scene) -> BTreeMap<&str, Option<&Shot>> {
    let mut out: BTreeMap<&str, Option<&Shot>> = BTreeMap::new();
    for shot in &scene.scenes {
        match out.get_mut(shot.id.as_str()) {
            None => {
                out.insert(shot.id.as_str(), Some(shot));
            }
            Some(existing) => {
                *existing = None;
            }
        }
    }
    out
}

/// Derives the durable lineage for an accepted `from_version -> to_version` transition.
///
/// `declared_retimes` names the shots an accepted operation list retimed with an explicit
/// `setShotDuration`. Shots removed in this transition become tombstones; shots newly introduced
/// have no map entry. Duplicate shot IDs are ambiguous and produce no map entry.
#[must_use]
pub fn derive_lineage(
    from_version: i32,
    to_version: i32,
    source_scene: &Scene,
    target_scene: &Scene,
    declared_retimes: &BTreeSet<String>,
) -> VersionLineage {
    let old_shots = unique_shots(source_scene);
    let new_shots = unique_shots(target_scene);
    let mut shots = Vec::new();
    let mut tombstones = Vec::new();
    for (shot_id, old_opt) in old_shots {
        let Some(old_shot) = old_opt else {
            continue;
        };
        let old_interval = interval(old_shot);
        match new_shots.get(shot_id) {
            None => tombstones.push(ShotTombstone {
                shot_id: shot_id.to_owned(),
                old: old_interval,
            }),
            Some(None) => {}
            Some(Some(new_shot)) => {
                let new_interval = interval(new_shot);
                let retimed = old_shot.duration_frames != new_shot.duration_frames;
                let declared = retimed && declared_retimes.contains(shot_id);
                shots.push(ShotLineage {
                    shot_id: shot_id.to_owned(),
                    old: old_interval,
                    new: new_interval,
                    retimed,
                    retimed_by_set_shot_duration: declared,
                });
            }
        }
    }
    VersionLineage {
        schema: LINEAGE_SCHEMA,
        from_version,
        to_version,
        shots,
        tombstones,
    }
}

/// Validates both stored scene bodies and derives their transition lineage JSON. Returns `None`
/// when either body is not a valid scene so callers persist no guessed lineage.
#[must_use]
pub fn derive_lineage_json(
    from_version: i32,
    to_version: i32,
    source_body: &str,
    target_body: &str,
    operations: &[Value],
) -> Option<Value> {
    let options = ValidateOptions { max_schema: 2 };
    let source_scene = validate_scene(source_body.as_bytes(), options).ok()?;
    let target_scene = validate_scene(target_body.as_bytes(), options).ok()?;
    let declared = declared_retimes_from_operations(operations);
    let lineage = derive_lineage(
        from_version,
        to_version,
        &source_scene,
        &target_scene,
        &declared,
    );
    serde_json::to_value(lineage).ok()
}

/// Builds the identity lineage record for a transition whose scene is unchanged.
#[must_use]
pub fn identity_lineage(from_version: i32, to_version: i32, scene: &Scene) -> VersionLineage {
    derive_lineage(from_version, to_version, scene, scene, &BTreeSet::new())
}

/// Maps one shot-local interval through the complete lineage chain `source_version -> target_version`.
///
/// Every transition from `source_version + 1` through `target_version` must be present and
/// adjacent. A missing record, a tombstone, an undeclared retime, a record that disagrees with
/// the scene interval, or a retime that clips the interval returns an uncertainty reason instead
/// of guessing. Local frame offsets are preserved for pure ripple and declared `setShotDuration`
/// retimes.
///
/// # Errors
/// Returns the safe reason code for the uncertain mapping.
pub fn map_shot_interval(
    source_version: i32,
    target_version: i32,
    source_scene: &Scene,
    target_scene: &Scene,
    shot_id: &str,
    interval: [i64; 2],
    lineage: &[VersionLineage],
) -> Result<[i64; 2], &'static str> {
    if source_version == target_version {
        return Ok(interval);
    }
    if target_version < source_version {
        return Err("missing_lineage");
    }
    let source_shots = unique_shots(source_scene);
    let target_shots = unique_shots(target_scene);
    let Some(Some(source_shot)) = source_shots.get(shot_id) else {
        return Err("missing_scene");
    };
    let Some(Some(target_shot)) = target_shots.get(shot_id) else {
        return Err("missing_scene");
    };
    let [old_start, old_end] = interval;
    if old_start < source_shot.start_frame
        || old_end
            > source_shot
                .start_frame
                .saturating_add(source_shot.duration_frames)
        || old_start >= old_end
    {
        return Err("invalid_interval");
    }
    let mut current_shot = interval_of(source_shot);
    let mut current_interval = interval;
    let mut expected_version = source_version.checked_add(1).ok_or("missing_lineage")?;
    if lineage.is_empty() {
        return Err("missing_lineage");
    }
    for record in lineage {
        if record.schema != LINEAGE_SCHEMA
            || record.from_version != expected_version.saturating_sub(1)
            || record.to_version != expected_version
        {
            return Err("missing_lineage");
        }
        if record
            .tombstones
            .iter()
            .any(|tombstone| tombstone.shot_id == shot_id)
        {
            return Err("shot_deleted");
        }
        let Some(entry) = record.shots.iter().find(|entry| entry.shot_id == shot_id) else {
            return Err("missing_lineage");
        };
        if entry.old != current_shot {
            return Err("lineage_mismatch");
        }
        if entry.retimed && !entry.retimed_by_set_shot_duration {
            return Err("retime_undeclared");
        }
        let [interval_start, interval_end] = current_interval;
        let [shot_start, _shot_end] = current_shot;
        let [next_shot_start, next_shot_end] = entry.new;
        let offset_start = interval_start
            .checked_sub(shot_start)
            .ok_or("invalid_interval")?;
        let offset_end = interval_end
            .checked_sub(shot_start)
            .ok_or("invalid_interval")?;
        let next_start = next_shot_start
            .checked_add(offset_start)
            .ok_or("clipped_interval")?;
        let next_end = next_shot_start
            .checked_add(offset_end)
            .ok_or("clipped_interval")?;
        if next_start < next_shot_start || next_end > next_shot_end || next_start >= next_end {
            return Err("clipped_interval");
        }
        current_shot = entry.new;
        current_interval = [next_start, next_end];
        if next_shot_end < next_shot_start {
            return Err("lineage_mismatch");
        }
        expected_version = expected_version.checked_add(1).ok_or("missing_lineage")?;
    }
    if expected_version.checked_sub(1) != Some(target_version)
        || current_shot != interval_of(target_shot)
    {
        return Err("lineage_mismatch");
    }
    Ok(current_interval)
}

fn interval_of(shot: &Shot) -> [i64; 2] {
    let [start, end] = interval(shot);
    [start, end]
}
