// The motion anchor wire format of spec section 5 and the placement a root has on each version.
// Frames are integers and ranges half-open; a range lives in one shot, its end may sit on the cut.

import type { PrismCommentDto } from "@rantai/api-client";
import { shotAt } from "./evaluate";
import { formatTime } from "./playback";
import type { MotionScene, MotionShot } from "./scene";

export type Pair = readonly [number, number];

export type MotionTarget =
  | { type: "layer"; layerId: string; local: Pair; stage: Pair }
  | { type: "point"; stage: Pair }
  | { type: "frame" };

export interface MotionAnchor {
  schema: 1;
  sceneId: string;
  startFrame: number;
  endFrameExclusive: number;
  referenceFrame: number;
  sceneOffsetFrames: number;
  fps: number;
  target: MotionTarget;
}

export interface FrameRange {
  start: number;
  endExclusive: number;
  /** The frame the target was picked on; `start ≤ reference < endExclusive`. */
  reference: number;
}

export const MAPPING_STATES = ["exact", "mapped", "needs_review", "manually_pinned"] as const;
export type MappingState = (typeof MAPPING_STATES)[number];

export interface Placement {
  state: MappingState;
  /** Where it sits on that version; null when it needs review. */
  anchor: MotionAnchor | null;
  /** The revision a re-pin must name; 0 when the version has no placement row yet. */
  revision: number;
}

const isInt = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v);
const isUnit = (v: unknown): v is number =>
  typeof v === "number" && Number.isFinite(v) && v >= 0 && v <= 1;

function readPair(v: unknown): Pair | null {
  if (!Array.isArray(v) || v.length !== 2 || !isUnit(v[0]) || !isUnit(v[1])) return null;
  return [v[0], v[1]];
}

function readTarget(v: unknown): MotionTarget | null {
  if (!v || typeof v !== "object") return null;
  const t = v as Record<string, unknown>;
  if (t.type === "frame") return { type: "frame" };
  const stage = readPair(t.stage);
  if (!stage) return null;
  if (t.type === "point") return { type: "point", stage };
  const local = readPair(t.local);
  if (t.type !== "layer" || !local || typeof t.layerId !== "string" || !t.layerId) return null;
  return { type: "layer", layerId: t.layerId, local, stage };
}

/** A stored anchor, or null when it is not a well-formed schema-1 motion anchor. */
export function readMotionAnchor(raw: unknown): MotionAnchor | null {
  if (!raw || typeof raw !== "object") return null;
  const a = raw as Record<string, unknown>;
  const target = readTarget(a.target);
  const start = a.startFrame;
  const end = a.endFrameExclusive;
  const reference = a.referenceFrame ?? start;
  if (a.schema !== 1 || typeof a.sceneId !== "string" || !target) return null;
  if (!isInt(start) || !isInt(end) || !isInt(reference) || !isInt(a.fps)) return null;
  if (!isInt(a.sceneOffsetFrames) || !(start <= reference && reference < end) || start < 0) {
    return null;
  }
  return {
    schema: 1,
    sceneId: a.sceneId,
    startFrame: start,
    endFrameExclusive: end,
    referenceFrame: reference,
    sceneOffsetFrames: a.sceneOffsetFrames,
    fps: a.fps,
    target,
  };
}

export type RangeProblem =
  /** End at or before start. */
  | { reason: "reversed" }
  /** Outside the film. */
  | { reason: "outside" }
  /** The pinned frame is not inside the range. */
  | { reason: "reference" }
  /** Runs past the cut at `cut`; it can be split there. */
  | { reason: "cross_shot"; cut: number };

/** Null when `[start, endExclusive)` is a valid range for a pin made on `reference`. */
export function rangeProblem(scene: MotionScene, range: FrameRange): RangeProblem | null {
  const { start, endExclusive: end, reference } = range;
  if (![start, end, reference].every(Number.isSafeInteger)) return { reason: "outside" };
  if (end <= start) return { reason: "reversed" };
  if (start < 0 || end > scene.durationFrames) return { reason: "outside" };
  if (reference < start || reference >= end) return { reason: "reference" };
  const shot = shotAt(scene, start) as MotionShot;
  const cut = shot.startFrame + shot.durationFrames;
  if (end > cut || reference >= cut) return { reason: "cross_shot", cut };
  return null;
}

/** The two halves of a range that crosses one or more cuts: up to the first cut, then the rest. */
export function splitAtCut(scene: MotionScene, range: FrameRange): [FrameRange, FrameRange] | null {
  const problem = rangeProblem(scene, range);
  if (problem?.reason !== "cross_shot" || range.reference >= problem.cut) return null;
  const next = shotAt(scene, problem.cut) as MotionShot;
  const restEnd = Math.min(range.endExclusive, next.startFrame + next.durationFrames);
  return [
    { start: range.start, endExclusive: problem.cut, reference: range.reference },
    { start: problem.cut, endExclusive: restEnd, reference: problem.cut },
  ];
}

/** Builds the wire anchor; null when the range is not valid for this scene. */
export function buildMotionAnchor(
  scene: MotionScene,
  range: FrameRange,
  target: MotionTarget,
): MotionAnchor | null {
  if (rangeProblem(scene, range)) return null;
  const shot = shotAt(scene, range.reference) as MotionShot;
  return {
    schema: 1,
    sceneId: shot.id,
    startFrame: range.start,
    endFrameExclusive: range.endExclusive,
    referenceFrame: range.reference,
    sceneOffsetFrames: range.reference - shot.startFrame,
    fps: scene.fps,
    target,
  };
}

/** "0:02.40" for one frame, "0:05.30–0:07.10" for a range (the end shown is exclusive). */
export function rangeLabel(start: number, endExclusive: number, fps: number): string {
  const from = formatTime(start, fps);
  return endExclusive > start + 1 ? `${from}–${formatTime(endExclusive, fps)}` : from;
}

/** What a target points at, by its layer's name in `scene` when the scene still has it. */
export function targetLabel(target: MotionTarget, scene: MotionScene | null): string {
  if (target.type === "frame") return "Whole frame";
  if (target.type === "point") return "Point";
  for (const shot of scene?.scenes ?? []) {
    const layer = shot.layers.find((l) => l.id === target.layerId);
    if (layer) return layer.name.trim() || layer.id;
  }
  return target.layerId;
}

const isState = (v: string): v is MappingState => (MAPPING_STATES as readonly string[]).includes(v);

/**
 * Where a motion root sits on `version`. The original version is exact; another version uses its
 * stored placement, and without one the root needs review: nothing is ever retargeted silently.
 */
export function placementOn(root: PrismCommentDto, version: number): Placement {
  const row = root.placements?.find((p) => p.version === version);
  if (row && isState(row.mappingState)) {
    const anchor = row.mappingState === "needs_review" ? null : readMotionAnchor(row.anchor);
    return {
      state: anchor || row.mappingState === "needs_review" ? row.mappingState : "needs_review",
      anchor,
      revision: row.placementRevision,
    };
  }
  if (root.version === version) {
    const anchor = readMotionAnchor(root.anchor);
    return { state: anchor ? "exact" : "needs_review", anchor, revision: 0 };
  }
  return { state: "needs_review", anchor: null, revision: 0 };
}

export const MAPPING_LABELS: Record<MappingState, string> = {
  exact: "Exact",
  mapped: "Mapped",
  needs_review: "Needs review",
  manually_pinned: "Re-pinned",
};
