// The scene a Motion Prism version stores as `motion.json` (schema 1 or 2), as the page reads it
// after the engine validated it. Coordinates are composition pixels; frames are integers and ranges
// half-open. Schema-2 fields the page only passes through stay loosely typed.

export const TRANSFORM_PROPERTIES = [
  "translateX",
  "translateY",
  "scaleX",
  "scaleY",
  "rotation",
  "opacity",
] as const;
export type TransformProperty = (typeof TRANSFORM_PROPERTIES)[number];

export const EASES = ["linear", "hold", "outCubic", "inOutCubic"] as const;
export type EasePreset = (typeof EASES)[number];
/** A preset name, or a schema-2 `cubicBezier` / `spring` object. */
export type Ease = EasePreset | Readonly<Record<string, unknown>>;

export interface MotionKey {
  /** Local to the owning scene. */
  frame: number;
  value: number;
  /** Belongs to the leaving key: it shapes the way to the next one. */
  ease: Ease;
}

/** Schema 2 adds `blur`; the inspector edits the transform properties. */
export type MotionKeys = Partial<Record<TransformProperty | "blur", readonly MotionKey[]>>;

/** A flat color, or a schema-2 gradient object. */
export type Paint = string | Readonly<Record<string, unknown>>;

/** `[left, top, width, height]` in untransformed composition pixels. */
export type Box = readonly [number, number, number, number];

interface LayerBase {
  id: string;
  name: string;
  z: number;
  /** Local to the owning scene, like `outFrameExclusive`. */
  inFrame: number;
  outFrameExclusive: number;
  box: Box;
  keys?: MotionKeys;
  /** Schema 2: the group this layer belongs to. */
  parent?: string;
  /** Schema 2: false keeps a layer out of hit-tests and pins. */
  selectable?: boolean;
}

export interface TextStyle {
  font: string;
  size: number;
  weight: number;
  fill: Paint;
  align?: "left" | "center" | "right";
  lineHeight?: number;
  letterSpacing?: number;
}

export interface TextLayer extends LayerBase {
  type: "text";
  text: string;
  style: TextStyle;
}

export interface ImageLayer extends LayerBase {
  type: "image";
  asset: string;
}

export interface ShapeLayer extends LayerBase {
  type: "shape";
  shape: "rect" | "ellipse" | "path";
  fill?: Paint;
  /** SVG path data in box-local pixels; only for `path`. */
  path?: string;
}

/** Schema 2: a transform and clip container; `select: "group"` makes it one target. */
export interface GroupLayer extends LayerBase {
  type: "group";
  clip?: boolean;
  select?: "group" | "children";
}

export type MotionLayer = TextLayer | ImageLayer | ShapeLayer | GroupLayer;

export interface MotionShot {
  id: string;
  name: string;
  startFrame: number;
  durationFrames: number;
  layers: readonly MotionLayer[];
  /** Schema 2: the incoming shot's transition (§11.11). */
  transition?: Readonly<Record<string, unknown>> | null;
}

export interface MotionAsset {
  id: string;
  /** Opaque, tenant-authorized file id; never a URL. */
  fileId: string;
  hash: string;
  mime: "image/png" | "image/jpeg" | "image/webp";
  bytes: number;
  width: number;
  height: number;
}

export interface MotionScene {
  schema: 1 | 2;
  width: number;
  height: number;
  fps: number;
  durationFrames: number;
  background: string;
  seed: number;
  assets: readonly MotionAsset[];
  scenes: readonly MotionShot[];
}

export const MOTION_FORMATS = [
  { id: "16:9", label: "16:9", width: 1920, height: 1080 },
  { id: "9:16", label: "9:16", width: 1080, height: 1920 },
  { id: "1:1", label: "1:1", width: 1080, height: 1080 },
] as const;
export type MotionFormat = (typeof MOTION_FORMATS)[number]["id"];

export const MOTION_FPS = 30;
export const MIN_FRAMES = 90;
export const MAX_FRAMES = 1800;

/** The shot that owns a film frame, or null outside the film. */
export function shotAt(scene: MotionScene, frame: number): MotionShot | null {
  for (const shot of scene.scenes) {
    if (frame >= shot.startFrame && frame < shot.startFrame + shot.durationFrames) return shot;
  }
  return null;
}
