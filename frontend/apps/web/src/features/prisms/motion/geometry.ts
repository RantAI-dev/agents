// The one door to scene geometry for review: hit-tests, projections and the layers a keyboard user
// can choose. Pins, anchors and the composer use only this interface, so the WebAssembly engine
// can replace the evaluator behind `evaluatorGeometry` without touching any UI.

import { apply, hitTestAll, placedLayers, shotAt } from "./evaluate";
import type { MotionLayer, MotionScene } from "./scene";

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
  /** Visible selectable layers at a frame, topmost first, for choosing one by name. */
  layersAt(frame: number): ChoosableLayer[];
  /** Frames inside a shot transition take no object pins (schema 2; schema 1 has none). */
  inTransition(frame: number): boolean;
  /** The id of the shot that owns a film frame. */
  shotIdAt(frame: number): string | null;
}

function layerName(layer: MotionLayer): string {
  return layer.name.trim() || layer.id;
}

/** The milestone-1 evaluator behind the geometry interface. */
export function evaluatorGeometry(scene: MotionScene): MotionGeometry {
  const names = new Map<string, string>();
  for (const shot of scene.scenes) for (const l of shot.layers) names.set(l.id, layerName(l));
  const toStage = (p: { x: number; y: number }): StagePoint => ({
    x: p.x / scene.width,
    y: p.y / scene.height,
  });
  const hitTest = (frame: number, point: StagePoint): GeometryHit[] =>
    hitTestAll(scene, frame, point).map((h) => ({
      layerId: h.layerId,
      name: names.get(h.layerId) ?? h.layerId,
      local: h.local,
    }));
  const stageOf = (frame: number, layerId: string, local: StagePoint): StagePoint | null => {
    const placed = placedLayers(scene, frame).find((p) => p.layer.id === layerId);
    if (!placed || placed.pose.opacity <= 0) return null;
    const [left, top, width, height] = placed.layer.box;
    return toStage(apply(placed.matrix, { x: left + local.x * width, y: top + local.y * height }));
  };
  return {
    width: scene.width,
    height: scene.height,
    hitTest,
    stageOf,
    project(frame, layerId, local) {
      const stage = stageOf(frame, layerId, local);
      if (!stage || !(stage.x >= 0 && stage.x <= 1 && stage.y >= 0 && stage.y <= 1)) return null;
      // Covered by a layer painted above it at that point: the pin would point at something else.
      if (hitTest(frame, stage)[0]?.layerId !== layerId) return null;
      return stage;
    },
    layersAt(frame) {
      return placedLayers(scene, frame)
        .filter((p) => p.pose.opacity > 0)
        .reverse()
        .map((p) => ({ layerId: p.layer.id, name: layerName(p.layer) }));
    },
    inTransition: () => false,
    shotIdAt: (frame) => shotAt(scene, frame)?.id ?? null,
  };
}
