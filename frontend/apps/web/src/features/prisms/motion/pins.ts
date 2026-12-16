// Present, then pin (spec section 4): a pointer on the film becomes a target on the frozen frame,
// and a stored target becomes a pin on any other frame. Coordinates are CSS pixels on the page and
// normalised stage units in anchors; device pixels never enter, so the pixel ratio cannot move a pin.

import type { FrameRange, MotionAnchor, MotionTarget, Pair } from "./anchor";
import type { GeometryHit, MotionGeometry, StagePoint } from "./geometry";

export interface Rect {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** The film's picture inside an element box, fitted whole and centred (letterboxed). */
export function contentRect(box: Rect, filmWidth: number, filmHeight: number): Rect {
  if (box.width <= 0 || box.height <= 0 || filmWidth <= 0 || filmHeight <= 0) {
    return { left: box.left, top: box.top, width: 0, height: 0 };
  }
  const scale = Math.min(box.width / filmWidth, box.height / filmHeight);
  const width = filmWidth * scale;
  const height = filmHeight * scale;
  return {
    left: box.left + (box.width - width) / 2,
    top: box.top + (box.height - height) / 2,
    width,
    height,
  };
}

/** A client point as a stage point, or null in the letterbox. Full precision until paint. */
export function clientToStage(
  box: Rect,
  filmWidth: number,
  filmHeight: number,
  clientX: number,
  clientY: number,
): StagePoint | null {
  const content = contentRect(box, filmWidth, filmHeight);
  if (content.width <= 0) return null;
  const x = (clientX - content.left) / content.width;
  const y = (clientY - content.top) / content.height;
  return x >= 0 && x <= 1 && y >= 0 && y <= 1 ? { x, y } : null;
}

/** A stage point in CSS pixels relative to the element box, for placing a pin over it. */
export function stageToBox(
  box: Pick<Rect, "width" | "height">,
  filmWidth: number,
  filmHeight: number,
  at: StagePoint,
): { x: number; y: number } {
  const content = contentRect(
    { left: 0, top: 0, width: box.width, height: box.height },
    filmWidth,
    filmHeight,
  );
  return { x: content.left + at.x * content.width, y: content.top + at.y * content.height };
}

/** The confirmed picture a click is about: version, build and frame together. */
export interface FrozenFrame {
  version: number;
  buildKey: string;
  frame: number;
}

export type Capture =
  | { kind: "letterbox" }
  /** Nothing has been presented yet, so there is no frame to pin to. */
  | { kind: "unconfirmed" }
  | {
      kind: "captured";
      at: FrozenFrame;
      stage: StagePoint;
      /** Topmost first; empty for a point on the background or inside a transition. */
      hits: GeometryHit[];
    };

/** Pointer down on the film: hit-test the frozen frame, never the frame shown at Post. */
export function capturePin(
  geometry: MotionGeometry,
  frozen: FrozenFrame | null,
  box: Rect,
  clientX: number,
  clientY: number,
): Capture {
  if (!frozen) return { kind: "unconfirmed" };
  const stage = clientToStage(box, geometry.width, geometry.height, clientX, clientY);
  if (!stage) return { kind: "letterbox" };
  const hits = geometry.inTransition(frozen.frame) ? [] : geometry.hitTest(frozen.frame, stage);
  return { kind: "captured", at: frozen, stage, hits };
}

/** Reads the element's CSS box at the moment of the click; its backing store size never matters. */
export function pointerCapture(
  geometry: MotionGeometry,
  frozen: FrozenFrame | null,
  element: { getBoundingClientRect(): Rect },
  clientX: number,
  clientY: number,
): Capture {
  const { left, top, width, height } = element.getBoundingClientRect();
  return capturePin(geometry, frozen, { left, top, width, height }, clientX, clientY);
}

const pair = (p: StagePoint): Pair => [p.x, p.y];
const clampUnit = (v: number) => Math.min(1, Math.max(0, v));

/** A choice in "Pin to": a layer under the pointer, the point itself or the whole frame. */
export interface TargetChoice {
  id: string;
  label: string;
  target: MotionTarget;
}

/** The layer hits of a capture (chosen one first), then the stage point, then the whole frame. */
export function captureChoices(capture: Extract<Capture, { kind: "captured" }>): TargetChoice[] {
  const choices: TargetChoice[] = capture.hits.map((h) => ({
    id: `layer:${h.layerId}`,
    label: h.name,
    target: {
      type: "layer",
      layerId: h.layerId,
      local: [clampUnit(h.local.x), clampUnit(h.local.y)],
      stage: pair(capture.stage),
    },
  }));
  choices.push({
    id: "point",
    label: "This point",
    target: { type: "point", stage: pair(capture.stage) },
  });
  choices.push(FRAME_CHOICE);
  return choices;
}

export const FRAME_CHOICE: TargetChoice = {
  id: "frame",
  label: "Frame only",
  target: { type: "frame" },
};

/** Keyboard choices at a frame: every visible layer by name at its centre, then the whole frame. */
export function layerChoices(geometry: MotionGeometry, frame: number): TargetChoice[] {
  const choices: TargetChoice[] = [];
  if (!geometry.inTransition(frame)) {
    for (const layer of geometry.layersAt(frame)) {
      const stage = geometry.stageOf(frame, layer.layerId, { x: 0.5, y: 0.5 });
      if (!stage || stage.x < 0 || stage.x > 1 || stage.y < 0 || stage.y > 1) continue;
      choices.push({
        id: `layer:${layer.layerId}`,
        label: layer.name,
        target: { type: "layer", layerId: layer.layerId, local: [0.5, 0.5], stage: pair(stage) },
      });
    }
  }
  choices.push(FRAME_CHOICE);
  return choices;
}

/** Where a pin is at `frame`, and whether `frame` is inside its time window. */
export interface PinSpot {
  at: StagePoint;
  /** Inside `[start, endExclusive)`; outside it the pin is shown quietly for discovery. */
  current: boolean;
}

/**
 * A stored target as a pin at `frame`: a layer follows its matrix while the layer is there to see
 * in the anchor's shot; a stage point shows only on its own interval; a whole-frame note has no pin.
 */
export function pinSpot(
  geometry: MotionGeometry,
  anchor: Pick<MotionAnchor, "sceneId" | "startFrame" | "endFrameExclusive" | "target">,
  frame: number,
): PinSpot | null {
  const current = frame >= anchor.startFrame && frame < anchor.endFrameExclusive;
  const { target } = anchor;
  if (target.type === "frame") return null;
  if (target.type === "point") {
    return current ? { at: { x: target.stage[0], y: target.stage[1] }, current } : null;
  }
  if (geometry.shotIdAt(frame) !== anchor.sceneId || geometry.inTransition(frame)) return null;
  const at = geometry.project(frame, target.layerId, { x: target.local[0], y: target.local[1] });
  return at ? { at, current } : null;
}

/** Stage point of a target picked on `range.reference`, recomputed from the geometry. */
export function targetStage(
  geometry: MotionGeometry,
  target: MotionTarget,
  range: FrameRange,
): MotionTarget | null {
  if (target.type !== "layer") return target;
  const stage = geometry.stageOf(range.reference, target.layerId, {
    x: target.local[0],
    y: target.local[1],
  });
  if (!stage || stage.x < 0 || stage.x > 1 || stage.y < 0 || stage.y > 1) return null;
  return { ...target, stage: [stage.x, stage.y] };
}

/** Pins closer than this many CSS pixels show as one count (spec section 4). */
export const GROUP_PX = 24;

/** Single-link groups of points closer than `threshold` CSS pixels, in input order. */
export function groupPins<T extends { x: number; y: number }>(
  pins: readonly T[],
  threshold = GROUP_PX,
): T[][] {
  const parent = pins.map((_, i) => i);
  const find = (i: number): number => {
    let r = i;
    while (parent[r] !== r) r = parent[r] as number;
    return r;
  };
  for (let i = 0; i < pins.length; i++) {
    for (let j = i + 1; j < pins.length; j++) {
      const a = pins[i] as T;
      const b = pins[j] as T;
      if (Math.hypot(a.x - b.x, a.y - b.y) < threshold) parent[find(j)] = find(i);
    }
  }
  const groups = new Map<number, T[]>();
  pins.forEach((p, i) => {
    const root = find(i);
    groups.set(root, [...(groups.get(root) ?? []), p]);
  });
  return [...groups.values()];
}
