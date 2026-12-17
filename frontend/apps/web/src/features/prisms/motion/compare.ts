// Before / After (spec §6.5): two engine players, one per cut, held at the same moment. A moment is
// a shot and a frame offset inside it, never an absolute frame. Timing links only through the
// server's explicit VersionLineage records: missing, inconsistent, clipped or undeclared maps never
// guess a counterpart. Only the visible side plays; whenever it stops or the person seeks or swaps,
// the other side is sent to its counterpart. A moment without one is shown as unmatched.

import type { MotionGeometry } from "./geometry";
import type { PlayRange } from "./playback";
import { type MotionScene, shotAt } from "./scene";

export type CompareSide = "before" | "after";

/** What the comparison needs from each side's player. */
export interface SideHandle {
  seek(frame: number): void;
  play(range: PlayRange | null): void;
  pause(): void;
}

export interface SideState {
  frame: number;
  playing: boolean;
  ready: boolean;
}

/** Frames of lead-in and lead-out around a change when playing it (about half a second). */
export const LEAD_FRAMES = 15;

/** The span "Play change" loops: every affected frame plus a short lead-in and lead-out. */
export function changeRange(
  frames: readonly (readonly [number, number])[],
  durationFrames: number,
): PlayRange | null {
  if (frames.length === 0) return null;
  const start = Math.min(...frames.map((f) => f[0]));
  const end = Math.max(...frames.map((f) => f[1]));
  return {
    start: Math.max(0, start - LEAD_FRAMES),
    endExclusive: Math.min(durationFrames, end + LEAD_FRAMES),
  };
}

/** The first changed frame, where the comparison opens: the edit is on screen at once. */
export function firstChanged(frames: readonly (readonly [number, number])[]): number {
  return frames.length ? Math.min(...frames.map((f) => f[0])) : 0;
}

export const inFrames = (frames: readonly (readonly [number, number])[], frame: number) =>
  frames.some(([a, b]) => frame >= a && frame < b);

type Pair = readonly [number, number];
const isRecord = (v: unknown): v is Record<string, unknown> =>
  !!v && typeof v === "object" && !Array.isArray(v);
const isInt = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v);
const isPair = (v: unknown): v is Pair =>
  Array.isArray(v) && v.length === 2 && isInt(v[0]) && isInt(v[1]) && v[0] >= 0 && v[1] > v[0];
const exactKeys = (v: Record<string, unknown>, keys: readonly string[]) =>
  Object.keys(v).length === keys.length && keys.every((k) => Object.hasOwn(v, k));

/** One continuing shot's server-declared frame map across a version transition. */
export interface LineageShot {
  shotId: string;
  old: Pair;
  new: Pair;
  retimed: boolean;
  retimedBySetShotDuration: boolean;
}

export interface LineageTombstone {
  shotId: string;
  old: Pair;
}

/** Durable `schema: 1` transition lineage, validated against both cuts before it can link anything. */
export interface VersionLineage {
  schema: 1;
  fromVersion: number;
  toVersion: number;
  shots: readonly LineageShot[];
  tombstones: readonly LineageTombstone[];
}

const intervalOf = (shot: MotionScene["scenes"][number]): Pair => [
  shot.startFrame,
  shot.startFrame + shot.durationFrames,
];

function uniqueShots(scene: MotionScene): Map<string, MotionScene["scenes"][number]> | null {
  const out = new Map<string, MotionScene["scenes"][number]>();
  for (const shot of scene.scenes) {
    if (out.has(shot.id)) return null;
    out.set(shot.id, shot);
  }
  return out;
}

const samePair = (a: Pair, b: Pair) => a[0] === b[0] && a[1] === b[1];

/**
 * Reads and validates one transition record against both cuts: schema 1, adjacent versions, unique
 * IDs, exact scene intervals, tombstones and duration flags. Null means the record cannot prove any
 * link and must not be used.
 */
export function readVersionLineage(
  raw: unknown,
  fromVersion: number,
  toVersion: number,
  fromScene: MotionScene,
  toScene: MotionScene,
): VersionLineage | null {
  if (
    !isRecord(raw) ||
    !exactKeys(raw, ["schema", "fromVersion", "toVersion", "shots", "tombstones"])
  ) {
    return null;
  }
  if (raw.schema !== 1 || raw.fromVersion !== fromVersion || raw.toVersion !== toVersion) {
    return null;
  }
  if (!isInt(fromVersion) || fromVersion <= 0 || toVersion !== fromVersion + 1) return null;
  if (fromScene.fps !== toScene.fps) return null;
  if (!Array.isArray(raw.shots) || !Array.isArray(raw.tombstones)) return null;
  const fromShots = uniqueShots(fromScene);
  const toShots = uniqueShots(toScene);
  if (!fromShots || !toShots) return null;
  const seen = new Set<string>();
  const shots: LineageShot[] = [];
  for (const item of raw.shots) {
    if (
      !isRecord(item) ||
      !exactKeys(item, ["shotId", "old", "new", "retimed", "retimedBySetShotDuration"]) ||
      typeof item.shotId !== "string" ||
      !item.shotId ||
      !isPair(item.old) ||
      !isPair(item.new) ||
      typeof item.retimed !== "boolean" ||
      typeof item.retimedBySetShotDuration !== "boolean" ||
      seen.has(item.shotId)
    ) {
      return null;
    }
    const source = fromShots.get(item.shotId);
    const target = toShots.get(item.shotId);
    if (!source || !target) return null;
    if (!samePair(item.old, intervalOf(source)) || !samePair(item.new, intervalOf(target))) {
      return null;
    }
    const retimed = source.durationFrames !== target.durationFrames;
    if (item.retimed !== retimed) return null;
    if (!retimed && item.retimedBySetShotDuration) return null;
    seen.add(item.shotId);
    shots.push({
      shotId: item.shotId,
      old: item.old,
      new: item.new,
      retimed: item.retimed,
      retimedBySetShotDuration: item.retimedBySetShotDuration,
    });
  }
  const tombstones: LineageTombstone[] = [];
  for (const item of raw.tombstones) {
    if (
      !isRecord(item) ||
      !exactKeys(item, ["shotId", "old"]) ||
      typeof item.shotId !== "string" ||
      !item.shotId ||
      !isPair(item.old) ||
      seen.has(item.shotId)
    ) {
      return null;
    }
    const source = fromShots.get(item.shotId);
    if (!source || toShots.has(item.shotId) || !samePair(item.old, intervalOf(source))) {
      return null;
    }
    seen.add(item.shotId);
    tombstones.push({ shotId: item.shotId, old: item.old });
  }
  return { schema: 1, fromVersion, toVersion, shots, tombstones };
}

interface ShotStep {
  forward: (frame: number) => number | null;
  backward: (frame: number) => number | null;
}

function stepFor(record: VersionLineage, fromScene: MotionScene, toScene: MotionScene): ShotStep {
  const entries = new Map(record.shots.map((e) => [e.shotId, e]));
  const deleted = new Set(record.tombstones.map((t) => t.shotId));
  const forward = (frame: number): number | null => {
    const shot = shotAt(fromScene, frame);
    if (!shot) return null;
    const entry = entries.get(shot.id);
    if (!entry || deleted.has(shot.id)) return null;
    if (entry.retimed && !entry.retimedBySetShotDuration) return null;
    if (frame < entry.old[0] || frame >= entry.old[1]) return null;
    const mapped = entry.new[0] + (frame - entry.old[0]);
    return mapped >= entry.new[0] && mapped < entry.new[1] ? mapped : null;
  };
  const backward = (frame: number): number | null => {
    const shot = shotAt(toScene, frame);
    if (!shot) return null;
    const entry = entries.get(shot.id);
    if (!entry || deleted.has(shot.id)) return null;
    if (entry.retimed && !entry.retimedBySetShotDuration) return null;
    if (frame < entry.new[0] || frame >= entry.new[1]) return null;
    const mapped = entry.old[0] + (frame - entry.new[0]);
    return mapped >= entry.old[0] && mapped < entry.old[1] ? mapped : null;
  };
  return { forward, backward };
}

/** Maps spans frame by frame, keeping only contiguous mapped runs and merging adjacent output. */
export function mapSpans(
  spans: readonly Pair[],
  map: (frame: number) => number | null,
): [number, number][] {
  const out: [number, number][] = [];
  for (const [a, b] of spans) {
    let runStart: number | null = null;
    let last: number | null = null;
    const flush = () => {
      if (runStart !== null && last !== null) out.push([runStart, last + 1]);
      runStart = null;
      last = null;
    };
    for (let f = a; f < b; f++) {
      const mapped = map(f);
      if (mapped === null) {
        flush();
        continue;
      }
      if (runStart === null || last === null) {
        runStart = mapped;
        last = mapped;
      } else if (mapped === last + 1) last = mapped;
      else {
        flush();
        runStart = mapped;
        last = mapped;
      }
    }
    flush();
  }
  return out.sort((x, y) => x[0] - y[0] || x[1] - y[1]);
}

export interface LineageMaps {
  toAfter: (frame: number) => number | null;
  toBefore: (frame: number) => number | null;
  toAfterSpans: (spans: readonly Pair[]) => [number, number][];
  toBeforeSpans: (spans: readonly Pair[]) => [number, number][];
}

export interface LineageRecordInput {
  fromVersion: number;
  toVersion: number;
  fromScene: MotionScene;
  toScene: MotionScene;
  lineage: unknown;
}

/**
 * Builds bidirectional maps for the complete adjacent chain `fromVersion -> toVersion`. Any missing,
 * non-adjacent or inconsistent record returns null so the comparison refuses to link. Per-shot
 * undeclared retimes and clipped offsets return null only for the affected moment.
 */
export function createLineageMaps(
  fromVersion: number,
  toVersion: number,
  records: readonly LineageRecordInput[],
): LineageMaps | null {
  if (!isInt(fromVersion) || !isInt(toVersion) || fromVersion <= 0 || toVersion < fromVersion) {
    return null;
  }
  if (fromVersion === toVersion) {
    const id = (f: number) => f;
    return {
      toAfter: id,
      toBefore: id,
      toAfterSpans: (s) => mapSpans(s, id),
      toBeforeSpans: (s) => mapSpans(s, id),
    };
  }
  const expected = toVersion - fromVersion;
  if (records.length !== expected) return null;
  const byFrom = new Map<number, LineageRecordInput>();
  for (const rec of records) {
    if (rec.toVersion !== rec.fromVersion + 1 || byFrom.has(rec.fromVersion)) return null;
    byFrom.set(rec.fromVersion, rec);
  }
  const steps: ShotStep[] = [];
  for (let v = fromVersion; v < toVersion; v++) {
    const rec = byFrom.get(v);
    if (!rec || rec.toVersion !== v + 1) return null;
    const parsed = readVersionLineage(rec.lineage, v, v + 1, rec.fromScene, rec.toScene);
    if (!parsed) return null;
    steps.push(stepFor(parsed, rec.fromScene, rec.toScene));
  }
  const toAfter = (frame: number): number | null => {
    let f: number | null = frame;
    for (const step of steps) {
      if (f === null) return null;
      f = step.forward(f);
    }
    return f;
  };
  const toBefore = (frame: number): number | null => {
    let f: number | null = frame;
    for (let i = steps.length - 1; i >= 0; i--) {
      if (f === null) return null;
      f = (steps[i] as ShotStep).backward(f);
    }
    return f;
  };
  return {
    toAfter,
    toBefore,
    toAfterSpans: (spans) => mapSpans(spans, toAfter),
    toBeforeSpans: (spans) => mapSpans(spans, toBefore),
  };
}

export interface SavedVersionInput {
  version: number;
  bodyContent?: string | null;
  lineage?: unknown;
}

/** Builds saved-version lineage maps from persisted version records and their bodies. */
export function savedLineageMaps(
  versions: readonly SavedVersionInput[],
  fromVersion: number,
  toVersion: number,
): LineageMaps | null {
  if (fromVersion === toVersion) return createLineageMaps(fromVersion, toVersion, []);
  if (!isInt(fromVersion) || !isInt(toVersion) || toVersion < fromVersion) return null;
  const scenes = new Map<number, MotionScene>();
  for (const v of versions) {
    if (!v.bodyContent) continue;
    try {
      const scene = JSON.parse(v.bodyContent) as MotionScene;
      if (scene && Array.isArray(scene.scenes) && Number.isSafeInteger(scene.durationFrames)) {
        scenes.set(v.version, scene);
      }
    } catch {
      // An unreadable version cannot prove lineage.
    }
  }
  const records: LineageRecordInput[] = [];
  for (let v = fromVersion; v < toVersion; v++) {
    const fromScene = scenes.get(v);
    const toScene = scenes.get(v + 1);
    const target = versions.find((x) => x.version === v + 1);
    if (!fromScene || !toScene || !target) return null;
    records.push({
      fromVersion: v,
      toVersion: v + 1,
      fromScene,
      toScene,
      lineage: target.lineage,
    });
  }
  return createLineageMaps(fromVersion, toVersion, records);
}

/** Where the other side is at a moment of this side, or null when it has no such moment. */
export type Counterpart = (frame: number, from: CompareSide) => number | null;

export function createCompareSync(initialSide: CompareSide, counterpart: Counterpart) {
  const handles: Partial<Record<CompareSide, SideHandle>> = {};
  const states: Record<CompareSide, SideState> = {
    before: { frame: 0, playing: false, ready: false },
    after: { frame: 0, playing: false, ready: false },
  };
  let side = initialSide;
  let target = 0;
  const other = (s: CompareSide): CompareSide => (s === "before" ? "after" : "before");

  /** The hidden side follows only to a real counterpart; otherwise it stays where it was. */
  const follow = (from: CompareSide, frame: number) => {
    const there = counterpart(frame, from);
    if (there !== null) handles[other(from)]?.seek(there);
  };

  return {
    get side() {
      return side;
    },
    /** The visible side's frame. */
    get frame() {
      return target;
    },
    /** Whether the other cut has this moment; when not, swapping to it is refused. */
    get linked() {
      return counterpart(target, side) !== null;
    },
    register(s: CompareSide, handle: SideHandle | null) {
      if (!handle) {
        delete handles[s];
        return;
      }
      handles[s] = handle;
      const at = s === side ? target : counterpart(target, side);
      if (at !== null) handle.seek(at);
    },
    /** The visible side goes to `frame`, the hidden one to its counterpart; the latest seek wins. */
    seek(frame: number) {
      target = frame;
      handles.before?.pause();
      handles.after?.pause();
      handles[side]?.seek(frame);
      follow(side, frame);
    },
    /** Shows the other cut at the same moment; false, and nothing moves, when it has none. */
    swap(to: CompareSide): boolean {
      if (to === side) return true;
      const there = counterpart(target, side);
      if (there === null) return false;
      handles[side]?.pause();
      const from = side;
      const was = target;
      side = to;
      target = there;
      handles[to]?.seek(there);
      handles[from]?.seek(was);
      return true;
    },
    play(range: PlayRange | null) {
      handles[other(side)]?.pause();
      handles[side]?.play(range);
    },
    pause() {
      handles[side]?.pause();
    },
    /** A side reported its picture; a stop on the visible side brings the hidden one along. */
    report(s: CompareSide, next: SideState) {
      const was = states[s];
      states[s] = next;
      if (s !== side) return;
      target = next.frame;
      if (was.playing && !next.playing) follow(s, next.frame);
    },
    state(s: CompareSide): SideState {
      return states[s];
    },
  };
}

export type CompareSync = ReturnType<typeof createCompareSync>;

/** The state a stage exposes for one candidate's After slot. */
export interface AfterSlotState {
  status: "loading" | "ready" | "failed";
  exact: boolean;
  pending: boolean;
  buildKey: string | null;
  version: number | null;
  generation: number;
  frame: number;
}

/** True only for the visible settled exact picture of this candidate build and version. */
export function afterSlotReady(
  slot: AfterSlotState,
  expected: { buildKey: string; version: number },
): boolean {
  return (
    slot.status === "ready" &&
    slot.exact &&
    !slot.pending &&
    slot.buildKey === expected.buildKey &&
    slot.version === expected.version &&
    Number.isSafeInteger(slot.generation) &&
    slot.generation > 0 &&
    Number.isSafeInteger(slot.frame) &&
    slot.frame >= 0
  );
}

/** Outlines of the changed layers on screen at a frame, as polygons in composition pixels. */
export function changedOutlines(
  geometry: MotionGeometry | null,
  frame: number,
  layers: readonly string[],
): { layerId: string; points: string }[] {
  if (!geometry) return [];
  const out: { layerId: string; points: string }[] = [];
  for (const layerId of layers) {
    const b = geometry.bounds(frame, layerId);
    if (!b) continue;
    out.push({ layerId, points: b.corners.map(([x, y]) => `${x},${y}`).join(" ") });
  }
  return out;
}
