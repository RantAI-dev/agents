// The one door to scene geometry for review: hit-tests, projections and the layers a keyboard user
// can choose. Pins, anchors and the composer use only this interface; the engine answers it
// (spec §11.13), and a frame-only stand-in keeps whole-frame comments working when it cannot load.

import type { Bounds, MotionFilm } from "@rantai/motion-engine";
import { type MotionLayer, type MotionScene, shotAt } from "./scene";

/** A point on the stage, 0–1 on each axis; outside that range lies in the letterbox. */
export interface StagePoint {
  x: number;
  y: number;
}

export interface GeometryHit {
  layerId: string;
  name: string;
  /** The point in the layer's untransformed box, 0–1 on each axis. */
  local: StagePoint;
}

export interface ChoosableLayer {
  layerId: string;
  name: string;
}

export interface MotionGeometry {
  readonly width: number;
  readonly height: number;
  /** Selectable layers under a stage point at a film frame, topmost first. */
  hitTest(frame: number, point: StagePoint): GeometryHit[];
  /**
   * Where a local point of a layer is on the stage at a frame, or null when the layer is not
   * there to see: outside its interval or shot, fully transparent, offstage or covered.
   */
  project(frame: number, layerId: string, local: StagePoint): StagePoint | null;
  /**
   * Where a local point of a layer is at a frame, ignoring what covers it; null when the layer is
   * not visible or fully transparent. Anchors store this as their stage fallback.
   */
  stageOf(frame: number, layerId: string, local: StagePoint): StagePoint | null;
  /** A layer's (or group's) box under its world matrix in composition pixels; null when unseen. */
  bounds(frame: number, layerId: string): Bounds | null;
  /** Visible selectable layers at a frame, topmost first, for choosing one by name. */
  layersAt(frame: number): ChoosableLayer[];
  /** Frames inside a shot transition take no object pins (schema 2; schema 1 has none). */
  inTransition(frame: number): boolean;
  /** The id of the shot that owns a film frame. */
  shotIdAt(frame: number): string | null;
  /** Object pins need the engine; without it only whole-frame comments are offered. */
  readonly objects: boolean;
  /** Frees the engine film behind it, if any. */
  dispose(): void;
}

function layerName(layer: MotionLayer): string {
  return layer.name.trim() || layer.id;
}

const inStage = (p: StagePoint) => p.x >= 0 && p.x <= 1 && p.y >= 0 && p.y <= 1;

/** The engine behind the geometry interface, for one version's validated scene. */
export function engineGeometry(film: MotionFilm, scene: MotionScene): MotionGeometry {
  const names = new Map<string, string>();
  for (const shot of scene.scenes) for (const l of shot.layers) names.set(l.id, layerName(l));
  const hitTest = (frame: number, point: StagePoint): GeometryHit[] =>
    film.hitTest(frame, point.x, point.y).map((h) => ({
      layerId: h.layerId,
      name: names.get(h.layerId) ?? h.layerId,
      local: { x: h.local[0], y: h.local[1] },
    }));
  const stageOf = (frame: number, layerId: string, local: StagePoint): StagePoint | null => {
    const pose = film.pose(frame, layerId);
    if (!pose?.visible || pose.effectiveOpacity <= 0) return null;
    const p = film.project(frame, layerId, local.x, local.y);
    return p ? { x: p[0], y: p[1] } : null;
  };
  return {
    width: scene.width,
    height: scene.height,
    objects: true,
    hitTest,
    stageOf,
    bounds: (frame, layerId) => film.bounds(frame, layerId),
    project(frame, layerId, local) {
      const stage = stageOf(frame, layerId, local);
      if (!stage || !inStage(stage)) return null;
      // Covered by a layer painted above it at that point: the pin would point at something else.
      if (hitTest(frame, stage)[0]?.layerId !== layerId) return null;
      return stage;
    },
    layersAt(frame) {
      const shot = shotAt(scene, frame);
      if (!shot) return [];
      // Paint order is z, then declaration (§11.12); the list reads topmost first.
      return shot.layers
        .map((layer, index) => ({ layer, index }))
        .sort((a, b) => a.layer.z - b.layer.z || a.index - b.index)
        .reverse()
        .filter(({ layer }) => {
          const pose = film.pose(frame, layer.id);
          return pose?.visible === true && pose.effectiveOpacity > 0;
        })
        .map(({ layer }) => ({ layerId: layer.id, name: layerName(layer) }));
    },
    inTransition: (frame) => film.transitionAt(frame) !== null,
    shotIdAt: (frame) => film.shotAt(frame),
    dispose: () => film.free(),
  };
}

/** No engine: the timeline still knows its shots, but nothing on the picture can be targeted. */
export function frameOnlyGeometry(scene: MotionScene): MotionGeometry {
  return {
    width: scene.width,
    height: scene.height,
    objects: false,
    hitTest: () => [],
    stageOf: () => null,
    bounds: () => null,
    project: () => null,
    layersAt: () => [],
    inTransition: () => false,
    shotIdAt: (frame) => shotAt(scene, frame)?.id ?? null,
    dispose: () => undefined,
  };
}
