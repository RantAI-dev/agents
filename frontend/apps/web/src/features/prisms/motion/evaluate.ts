// Pure frame → pose evaluation for a validated scene. The player paints from this and nothing else,
// and pins (milestone 2) hit-test and follow layers with the same matrices.

import type {
  Ease,
  MotionKey,
  MotionLayer,
  MotionScene,
  MotionShot,
  TransformProperty,
} from "./scene";

export interface Pose {
  translateX: number;
  translateY: number;
  scaleX: number;
  scaleY: number;
  /** Clockwise degrees. */
  rotation: number;
  opacity: number;
  /** Inside the layer's `[inFrame, outFrameExclusive)` within its shot. */
  visible: boolean;
}

/** A 2D affine matrix in canvas order: x' = a·x + c·y + e, y' = b·x + d·y + f. */
export interface Matrix {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
}

export interface Point {
  x: number;
  y: number;
}

/** A layer as it stands at one film frame. */
export interface PlacedLayer {
  layer: MotionLayer;
  pose: Pose;
  /** Untransformed stage pixels → stage pixels. */
  matrix: Matrix;
}

export interface LayerHit {
  layerId: string;
  /** The point in the layer's untransformed box, 0–1 on each axis. */
  local: Point;
}

export interface Bounds {
  left: number;
  top: number;
  width: number;
  height: number;
  /** The transformed box corners, clockwise from the box's own top left. */
  corners: readonly [Point, Point, Point, Point];
}

const DEFAULTS: Record<TransformProperty, number> = {
  translateX: 0,
  translateY: 0,
  scaleX: 1,
  scaleY: 1,
  rotation: 0,
  opacity: 1,
};

export function ease(kind: Ease, t: number): number {
  switch (kind) {
    case "linear":
      return t;
    case "hold":
      return 0;
    case "outCubic":
      return 1 - (1 - t) ** 3;
    case "inOutCubic":
      return t < 0.5 ? 4 * t ** 3 : 1 - (-2 * t + 2) ** 3 / 2;
  }
}

/** The value of one property at a shot-local frame; endpoints hold outside the keyed interval. */
export function valueAt(keys: readonly MotionKey[] | undefined, frame: number, fallback: number) {
  const first = keys?.[0];
  if (!keys || !first) return fallback;
  if (frame <= first.frame) return first.value;
  for (let i = 0; i < keys.length - 1; i++) {
    const from = keys[i] as MotionKey;
    const to = keys[i + 1] as MotionKey;
    if (frame < to.frame) {
      const t = (frame - from.frame) / (to.frame - from.frame);
      return from.value + (to.value - from.value) * ease(from.ease, t);
    }
  }
  return (keys[keys.length - 1] as MotionKey).value;
}

/** The shot that owns a film frame, or null outside the film. */
export function shotAt(scene: MotionScene, frame: number): MotionShot | null {
  for (const shot of scene.scenes) {
    if (frame >= shot.startFrame && frame < shot.startFrame + shot.durationFrames) return shot;
  }
  return null;
}

export function poseAt(layer: MotionLayer, localFrame: number): Pose {
  const keys = layer.keys ?? {};
  const v = (p: TransformProperty) => valueAt(keys[p], localFrame, DEFAULTS[p]);
  return {
    translateX: v("translateX"),
    translateY: v("translateY"),
    scaleX: v("scaleX"),
    scaleY: v("scaleY"),
    rotation: v("rotation"),
    opacity: Math.min(1, Math.max(0, v("opacity"))),
    visible: localFrame >= layer.inFrame && localFrame < layer.outFrameExclusive,
  };
}

/** Pose of a layer at a film frame; not visible when its shot is not on screen. */
export function evaluateLayer(scene: MotionScene, layerId: string, frame: number): Pose | null {
  for (const shot of scene.scenes) {
    const layer = shot.layers.find((l) => l.id === layerId);
    if (!layer) continue;
    const local = frame - shot.startFrame;
    const pose = poseAt(layer, local);
    const onScreen = local >= 0 && local < shot.durationFrames;
    return { ...pose, visible: pose.visible && onScreen };
  }
  return null;
}

/** Translate · rotate · scale about the box centre. */
export function layerMatrix(layer: MotionLayer, pose: Pose): Matrix {
  const [left, top, width, height] = layer.box;
  const cx = left + width / 2;
  const cy = top + height / 2;
  const r = (pose.rotation * Math.PI) / 180;
  const cos = Math.cos(r);
  const sin = Math.sin(r);
  const a = cos * pose.scaleX;
  const b = sin * pose.scaleX;
  const c = -sin * pose.scaleY;
  const d = cos * pose.scaleY;
  return {
    a,
    b,
    c,
    d,
    e: cx + pose.translateX - (a * cx + c * cy),
    f: cy + pose.translateY - (b * cx + d * cy),
  };
}

export function apply(m: Matrix, p: Point): Point {
  return { x: m.a * p.x + m.c * p.y + m.e, y: m.b * p.x + m.d * p.y + m.f };
}

export function invert(m: Matrix): Matrix | null {
  const det = m.a * m.d - m.b * m.c;
  if (!Number.isFinite(det) || Math.abs(det) < 1e-12) return null;
  return {
    a: m.d / det,
    b: -m.b / det,
    c: -m.c / det,
    d: m.a / det,
    e: (m.c * m.f - m.d * m.e) / det,
    f: (m.b * m.e - m.a * m.f) / det,
  };
}

/** The visible layers at a film frame in paint order: by `z`, then declaration order. */
export function placedLayers(scene: MotionScene, frame: number): PlacedLayer[] {
  const shot = shotAt(scene, frame);
  if (!shot) return [];
  const local = frame - shot.startFrame;
  return shot.layers
    .map((layer, index) => ({ layer, index, pose: poseAt(layer, local) }))
    .filter((p) => p.pose.visible)
    .sort((x, y) => x.layer.z - y.layer.z || x.index - y.index)
    .map(({ layer, pose }) => ({ layer, pose, matrix: layerMatrix(layer, pose) }));
}

function inside(layer: MotionLayer, local: Point): boolean {
  if (local.x < 0 || local.x > 1 || local.y < 0 || local.y > 1) return false;
  if (layer.type === "shape" && layer.shape === "ellipse") {
    return (local.x - 0.5) ** 2 + (local.y - 0.5) ** 2 <= 0.25;
  }
  return true;
}

/**
 * Every layer under a normalized stage point, topmost first. A point outside 0–1 lies in the
 * letterbox and hits nothing; fully transparent and singular layers cannot be hit.
 */
export function hitTestAll(scene: MotionScene, frame: number, point: Point): LayerHit[] {
  if (!(point.x >= 0 && point.x <= 1 && point.y >= 0 && point.y <= 1)) return [];
  const stage = { x: point.x * scene.width, y: point.y * scene.height };
  const hits: LayerHit[] = [];
  for (const placed of placedLayers(scene, frame).reverse()) {
    if (placed.pose.opacity <= 0) continue;
    const inverse = invert(placed.matrix);
    if (!inverse) continue;
    const p = apply(inverse, stage);
    const [left, top, width, height] = placed.layer.box;
    const local = { x: (p.x - left) / width, y: (p.y - top) / height };
    if (inside(placed.layer, local)) hits.push({ layerId: placed.layer.id, local });
  }
  return hits;
}

export function hitTest(scene: MotionScene, frame: number, point: Point): LayerHit | null {
  return hitTestAll(scene, frame, point)[0] ?? null;
}

/** Stage-pixel bounds of a layer at a frame, or null when it is not on screen. */
export function bounds(scene: MotionScene, frame: number, layerId: string): Bounds | null {
  const placed = placedLayers(scene, frame).find((p) => p.layer.id === layerId);
  if (!placed) return null;
  const [left, top, width, height] = placed.layer.box;
  const corners = [
    apply(placed.matrix, { x: left, y: top }),
    apply(placed.matrix, { x: left + width, y: top }),
    apply(placed.matrix, { x: left + width, y: top + height }),
    apply(placed.matrix, { x: left, y: top + height }),
  ] as const;
  const xs = corners.map((p) => p.x);
  const ys = corners.map((p) => p.y);
  const minX = Math.min(...xs);
  const minY = Math.min(...ys);
  return {
    left: minX,
    top: minY,
    width: Math.max(...xs) - minX,
    height: Math.max(...ys) - minY,
    corners,
  };
}
