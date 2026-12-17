//! Transitive scope impact and draw-hash comparison for Motion proposals (§6, §11.14).
//!
//! Impact is derived from both the base and candidate graphs: changed layers, descendants,
//! mask sources/consumers, transition windows and the outgoing shot's held last frame.

use std::collections::{BTreeMap, BTreeSet};

use agents_motion::schema::{Layer, Scene, Shot};
use agents_motion::{Film, Fonts};

use super::proposal_scope::ScopePlan;
use super::proposal_validate::{CandidateError, ProposalFlags};

pub(crate) struct GraphImpact {
    /// Shot id -> directly or transitively affected layer ids.
    pub(crate) layers: BTreeMap<String, BTreeSet<String>>,
    /// Shot id -> affected local frames.
    pub(crate) frames: BTreeMap<String, BTreeSet<i64>>,
    pub(crate) new_mask_sources: BTreeSet<(String, String)>,
    pub(crate) changed_transitions: BTreeSet<String>,
    /// Shots whose pixels can change only through a cross-shot transition.
    pub(crate) cross_shot_shots: BTreeSet<String>,
}

fn fail(code: &'static str, message: &str) -> CandidateError {
    CandidateError {
        error_code: code,
        diagnostics: vec![message.to_owned()],
    }
}

fn find_layer<'a>(shot: &'a Shot, id: &str) -> Option<&'a Layer> {
    shot.layers.iter().find(|layer| layer.id == id)
}

fn descendants(shot: &Shot, root_id: &str) -> BTreeSet<String> {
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

fn mask_sources(shot: &Shot) -> BTreeSet<String> {
    shot.layers
        .iter()
        .filter_map(|layer| layer.mask.as_ref().map(|mask| mask.layer.clone()))
        .collect()
}

fn mask_consumers(shot: &Shot) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for layer in &shot.layers {
        if let Some(mask) = &layer.mask {
            out.entry(mask.layer.clone())
                .or_default()
                .insert(layer.id.clone());
        }
    }
    out
}

fn add_span(frames: &mut BTreeSet<i64>, start: i64, end: i64, duration: i64) {
    let lo = start.clamp(0, duration);
    let hi = end.clamp(0, duration);
    for frame in lo..hi {
        frames.insert(frame);
    }
}

fn transition_window(shot: &Shot, duration_frames: i64) -> i64 {
    shot.transition
        .as_ref()
        .map_or(0, |transition| transition.duration_frames)
        .clamp(0, duration_frames)
}

/// Derives transitive affected ids and local frames from both graphs.
pub(crate) fn derive_impact(base: &Scene, candidate: &Scene) -> GraphImpact {
    let mut impact = GraphImpact {
        layers: BTreeMap::new(),
        frames: BTreeMap::new(),
        new_mask_sources: BTreeSet::new(),
        changed_transitions: BTreeSet::new(),
        cross_shot_shots: BTreeSet::new(),
    };
    for (base_shot, cand_shot) in base.scenes.iter().zip(candidate.scenes.iter()) {
        let shot_id = base_shot.id.clone();
        let mut changed: BTreeSet<String> = BTreeSet::new();
        for (base_layer, cand_layer) in base_shot.layers.iter().zip(cand_shot.layers.iter()) {
            if base_layer != cand_layer {
                changed.insert(base_layer.id.clone());
            }
            let old_source = base_layer.mask.as_ref().map(|mask| mask.layer.as_str());
            let new_source = cand_layer.mask.as_ref().map(|mask| mask.layer.as_str());
            if old_source != new_source {
                if let Some(source) = old_source {
                    changed.insert(source.to_owned());
                }
                if let Some(source) = new_source {
                    changed.insert(source.to_owned());
                }
            }
        }
        let before_sources = mask_sources(base_shot);
        let after_sources = mask_sources(cand_shot);
        for source in after_sources.difference(&before_sources) {
            impact
                .new_mask_sources
                .insert((shot_id.clone(), source.clone()));
            changed.insert(source.clone());
        }
        for source in before_sources.difference(&after_sources) {
            changed.insert((*source).clone());
        }
        // Propagate through group children and mask consumers in both graphs.
        let mut stable = false;
        while !stable {
            stable = true;
            let current: Vec<String> = changed.iter().cloned().collect();
            for id in current {
                for shot in [base_shot, cand_shot] {
                    for child in descendants(shot, &id) {
                        if changed.insert(child) {
                            stable = false;
                        }
                    }
                    for consumer in mask_consumers(shot).get(&id).into_iter().flatten() {
                        if changed.insert(consumer.clone()) {
                            stable = false;
                        }
                    }
                }
            }
        }
        for id in &changed {
            for shot in [base_shot, cand_shot] {
                if let Some(layer) = find_layer(shot, id) {
                    let duration = shot.duration_frames;
                    add_span(
                        impact.frames.entry(shot_id.clone()).or_default(),
                        layer.in_frame,
                        layer.out_frame_exclusive,
                        duration,
                    );
                }
            }
        }
        if base_shot.duration_frames != cand_shot.duration_frames {
            let max_duration = base_shot.duration_frames.max(cand_shot.duration_frames);
            add_span(
                impact.frames.entry(shot_id.clone()).or_default(),
                0,
                max_duration,
                max_duration,
            );
        }
        if base_shot.transition != cand_shot.transition {
            impact.changed_transitions.insert(shot_id.clone());
            let max_transition = transition_window(base_shot, base_shot.duration_frames)
                .max(transition_window(cand_shot, cand_shot.duration_frames));
            add_span(
                impact.frames.entry(shot_id.clone()).or_default(),
                0,
                max_transition,
                cand_shot.duration_frames.max(base_shot.duration_frames),
            );
            if let Some(index) = base.scenes.iter().position(|shot| shot.id == base_shot.id)
                && index > 0
                && let Some(previous) = base.scenes.get(index - 1)
                && previous.duration_frames > 0
            {
                impact
                    .frames
                    .entry(previous.id.clone())
                    .or_default()
                    .insert(previous.duration_frames - 1);
            }
        }
        if !changed.is_empty() {
            impact.layers.insert(shot_id, changed);
        }
    }
    // Transition propagation: an outgoing shot's last frame feeds the next shot's transition.
    for (index, base_shot) in base.scenes.iter().enumerate() {
        let Some(next) = base.scenes.get(index + 1) else {
            break;
        };
        let cand_next = candidate.scenes.get(index + 1);
        let next_has_transition = base_shot.start_frame.checked_add(base_shot.duration_frames)
            == Some(next.start_frame)
            && (next.transition.is_some()
                || cand_next.is_some_and(|shot| shot.transition.is_some()));
        if !next_has_transition {
            continue;
        }
        let cand_shot = candidate.scenes.get(index);
        let last_frames: Vec<i64> = [Some(base_shot), cand_shot]
            .into_iter()
            .flatten()
            .map(|shot| shot.duration_frames - 1)
            .filter(|frame| *frame >= 0)
            .collect();
        let outgoing_changed = last_frames.iter().any(|frame| {
            impact
                .frames
                .get(&base_shot.id)
                .is_some_and(|frames| frames.contains(frame))
        });
        if outgoing_changed {
            let max_transition = transition_window(next, next.duration_frames)
                .max(cand_next.map_or(0, |shot| transition_window(shot, shot.duration_frames)));
            add_span(
                impact.frames.entry(next.id.clone()).or_default(),
                0,
                max_transition,
                next.duration_frames,
            );
            impact.cross_shot_shots.insert(next.id.clone());
        }
    }
    impact
}

fn shot_scope(plan: &ScopePlan, flags: ProposalFlags, shot_id: &str) -> bool {
    plan.film
        || flags.allow_duration_change
        || plan
            .scenes
            .get(shot_id)
            .is_some_and(|allowance| allowance.all_layers)
}

pub(crate) fn validate_impact_scope(
    base: &Scene,
    candidate: &Scene,
    plan: &ScopePlan,
    flags: ProposalFlags,
    impact: &GraphImpact,
) -> Result<(), CandidateError> {
    if plan.film {
        return Ok(());
    }
    for shot_id in &impact.changed_transitions {
        if !shot_scope(plan, flags, shot_id) {
            return Err(fail(
                "conflict",
                "conflict: changing a transition requires explicit shot or ripple scope.",
            ));
        }
    }
    for (shot_id, source) in &impact.new_mask_sources {
        if !shot_scope(plan, flags, shot_id) {
            return Err(fail(
                "conflict",
                "conflict: a new mask source requires explicit shot or ripple scope.",
            ));
        }
        let _ = source;
    }
    for (shot_id, layers) in &impact.layers {
        let Some(allowance) = plan.scenes.get(shot_id) else {
            return Err(fail(
                "conflict",
                "conflict: operation affects a scene outside the selected threads.",
            ));
        };
        if !allowance.all_layers {
            for layer in layers {
                if !allowance.layers.contains(layer) {
                    return Err(fail(
                        "conflict",
                        "conflict: an unrelated layer changed outside the selected threads.",
                    ));
                }
            }
        }
    }
    for shot_id in &impact.cross_shot_shots {
        if !shot_scope(plan, flags, shot_id) {
            return Err(fail(
                "conflict",
                "conflict: a cross-shot transition change requires explicit shot or ripple scope.",
            ));
        }
    }
    let _ = (base, candidate);
    Ok(())
}

pub(crate) fn verify_draw_hashes(
    base: &Scene,
    candidate: &Scene,
    plan: &ScopePlan,
    impact: &GraphImpact,
    fonts: &Fonts,
) -> Result<(), CandidateError> {
    if plan.film {
        return Ok(());
    }
    let base_film = Film::prepare(base.clone(), fonts)
        .map_err(|_| fail("motion_invalid", "invalid candidate"))?;
    let cand_film = Film::prepare(candidate.clone(), fonts)
        .map_err(|_| fail("motion_invalid", "invalid candidate"))?;
    for (base_shot, cand_shot) in base.scenes.iter().zip(candidate.scenes.iter()) {
        if base_shot.id != cand_shot.id {
            continue;
        }
        let allowed = impact.frames.get(&base_shot.id);
        let max_duration = base_shot.duration_frames.max(cand_shot.duration_frames);
        for local in 0..max_duration {
            if allowed.is_some_and(|frames| frames.contains(&local)) {
                continue;
            }
            let (Some(base_abs), Some(cand_abs)) = (
                base_shot.start_frame.checked_add(local),
                cand_shot.start_frame.checked_add(local),
            ) else {
                return Err(fail(
                    "conflict",
                    "conflict: the proposal changes frames outside the selected scope.",
                ));
            };
            let (Ok(base_abs), Ok(cand_abs)) = (u32::try_from(base_abs), u32::try_from(cand_abs))
            else {
                return Err(fail(
                    "conflict",
                    "conflict: the proposal changes frames outside the selected scope.",
                ));
            };
            if local >= base_shot.duration_frames || local >= cand_shot.duration_frames {
                return Err(fail(
                    "conflict",
                    "conflict: the proposal changes frames outside the selected scope.",
                ));
            }
            let base_hash = base_film
                .draw_list(base_abs)
                .map_err(|_| fail("motion_invalid", "invalid candidate"))?
                .sha256();
            let cand_hash = cand_film
                .draw_list(cand_abs)
                .map_err(|_| fail("motion_invalid", "invalid candidate"))?
                .sha256();
            if base_hash != cand_hash {
                return Err(fail(
                    "conflict",
                    "conflict: the proposal changes pixels outside the selected scope.",
                ));
            }
        }
    }
    Ok(())
}
