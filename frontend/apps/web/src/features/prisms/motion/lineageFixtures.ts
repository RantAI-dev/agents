// Shared fixtures for server-lineage comparison tests.

import { createLineageMaps } from "./compare";
import type { MotionScene } from "./scene";
import { reviewFilm } from "./testScenes";

export const base = reviewFilm();

/** The base film re-cut: shots in this order with these lengths; an unknown id is a new shot. */
export function cut(shots: [id: string, frames: number][]): MotionScene {
  let at = 0;
  const scenes = shots.map(([id, frames]) => {
    const known = base.scenes.find((s) => s.id === id);
    const shot = {
      ...(known ?? { id, name: id, layers: [] }),
      startFrame: at,
      durationFrames: frames,
    };
    at += frames;
    return shot;
  });
  return { ...base, scenes, durationFrames: at };
}

export const span = (scene: MotionScene, id: string): [number, number] | null => {
  const shot = scene.scenes.find((s) => s.id === id);
  return shot ? [shot.startFrame, shot.startFrame + shot.durationFrames] : null;
};

export function serverLineage(
  before: MotionScene,
  after: MotionScene,
  opts: { declared?: readonly string[]; from?: number; to?: number } = {},
) {
  const declared = new Set(opts.declared ?? []);
  const shots = [];
  const tombstones = [];
  for (const shot of before.scenes) {
    const old = span(before, shot.id);
    if (!old) continue;
    const next = span(after, shot.id);
    if (!next) {
      tombstones.push({ shotId: shot.id, old });
      continue;
    }
    const retimed = old[1] - old[0] !== next[1] - next[0];
    shots.push({
      shotId: shot.id,
      old,
      new: next,
      retimed,
      retimedBySetShotDuration: retimed && declared.has(shot.id),
    });
  }
  return {
    schema: 1,
    fromVersion: opts.from ?? 1,
    toVersion: opts.to ?? 2,
    shots,
    tombstones,
  };
}

export const mapsFor = (
  before: MotionScene,
  after: MotionScene,
  lineage: unknown,
  from = 1,
  to = 2,
) =>
  createLineageMaps(from, to, [
    { fromVersion: from, toVersion: to, fromScene: before, toScene: after, lineage },
  ]);

export const between = (
  before: MotionScene,
  after: MotionScene,
  declared: readonly string[] = [],
) => {
  const maps = mapsFor(before, after, serverLineage(before, after, { declared }));
  if (!maps) throw new Error("valid lineage did not map");
  return {
    toAfter: (f: number) => maps.toAfter(f),
    toBefore: (f: number) => maps.toBefore(f),
    maps,
  };
};
