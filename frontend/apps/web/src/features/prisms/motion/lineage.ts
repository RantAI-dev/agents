// Durable server lineage records and validation for Before/After comparison maps.

import { type MotionScene, shotAt } from "./scene";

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

const samePair = (a: Pair, b: Pair) => a[0] === b[0] && a[1] === b[1];
const nonEmpty = (v: unknown): v is string => typeof v === "string" && v.length > 0;
const positiveInt = (v: unknown): v is number => isInt(v) && v > 0;

/**
 * Parses a persisted Motion scene strictly enough to prove its shot intervals: schema, dimensions,
 * frame rate, contiguous unique shots and layers. Malformed or partial records return null.
 */
export function parseSavedScene(body: string | null | undefined): MotionScene | null {
  if (!body) return null;
  let raw: unknown;
  try {
    raw = JSON.parse(body);
  } catch {
    return null;
  }
  if (!isRecord(raw)) return null;
  if (raw.schema !== 1 && raw.schema !== 2) return null;
  if (!positiveInt(raw.width) || !positiveInt(raw.height) || !positiveInt(raw.fps)) return null;
  if (!positiveInt(raw.durationFrames) || !Array.isArray(raw.scenes) || raw.scenes.length === 0) {
    return null;
  }
  if (typeof raw.background !== "string" || !Array.isArray(raw.assets)) return null;
  if (typeof raw.seed !== "number" || !Number.isFinite(raw.seed)) return null;
  const ids = new Set<string>();
  let at = 0;
  for (const shot of raw.scenes) {
    if (!isRecord(shot) || !nonEmpty(shot.id) || ids.has(shot.id)) return null;
    if (!isInt(shot.startFrame) || shot.startFrame !== at) return null;
    if (!positiveInt(shot.durationFrames) || !Array.isArray(shot.layers)) return null;
    ids.add(shot.id);
    at += shot.durationFrames;
  }
  if (at !== raw.durationFrames) return null;
  return raw as unknown as MotionScene;
}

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
  const validCut = (scene: MotionScene): Map<string, MotionScene["scenes"][number]> | null => {
    if (!isInt(scene.durationFrames) || scene.durationFrames <= 0) return null;
    let at = 0;
    const map = new Map<string, MotionScene["scenes"][number]>();
    for (const shot of scene.scenes) {
      if (
        !isRecord(shot) ||
        !nonEmpty(shot.id) ||
        map.has(shot.id) ||
        !isInt(shot.startFrame) ||
        shot.startFrame !== at ||
        !positiveInt(shot.durationFrames)
      ) {
        return null;
      }
      map.set(shot.id, shot);
      at += shot.durationFrames;
    }
    return at === scene.durationFrames ? map : null;
  };
  const fromShots = validCut(fromScene);
  const toShots = validCut(toScene);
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
  // Every shot of the old cut must be explicitly carried or tombstoned; an incomplete map never links.
  for (const id of fromShots.keys()) if (!seen.has(id)) return null;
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
  if (!isInt(fromVersion) || !isInt(toVersion) || fromVersion <= 0 || toVersion < fromVersion) {
    return null;
  }
  const byVersion = new Map<number, SavedVersionInput>();
  for (const v of versions) {
    if (!isInt(v.version) || v.version <= 0 || byVersion.has(v.version)) return null;
    byVersion.set(v.version, v);
  }
  if (fromVersion === toVersion) return createLineageMaps(fromVersion, toVersion, []);
  const scenes = new Map<number, MotionScene>();
  for (let v = fromVersion; v <= toVersion; v++) {
    const scene = parseSavedScene(byVersion.get(v)?.bodyContent);
    if (scene) scenes.set(v, scene);
  }
  const records: LineageRecordInput[] = [];
  for (let v = fromVersion; v < toVersion; v++) {
    const fromScene = scenes.get(v);
    const toScene = scenes.get(v + 1);
    const target = byVersion.get(v + 1);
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

export interface SavedCompare {
  baseVersion: number;
  nextVersion: number;
  before: MotionScene;
  after: MotionScene;
  /** Validated maps for the selected cut and its previous saved cut; null never guesses. */
  maps: LineageMaps | null;
}

/** The saved transition into `selectedVersion` from the saved cut before it. */
export function savedCompareAt(
  versions: readonly SavedVersionInput[],
  selectedVersion: number,
): SavedCompare | null {
  let previous: number | null = null;
  let selected: SavedVersionInput | null = null;
  const seen = new Set<number>();
  for (const v of versions) {
    if (!isInt(v.version) || v.version <= 0 || seen.has(v.version)) return null;
    seen.add(v.version);
    if (v.version === selectedVersion) selected = v;
    if (v.version < selectedVersion && (previous === null || v.version > previous)) {
      previous = v.version;
    }
  }
  if (!selected || previous === null) return null;
  const before = parseSavedScene(versions.find((v) => v.version === previous)?.bodyContent);
  const after = parseSavedScene(selected.bodyContent);
  if (!before || !after) return null;
  return {
    baseVersion: previous,
    nextVersion: selectedVersion,
    before,
    after,
    maps: savedLineageMaps(versions, previous, selectedVersion),
  };
}
