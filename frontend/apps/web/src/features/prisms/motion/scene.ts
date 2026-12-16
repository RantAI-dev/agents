// Motion Prism schema 1: the typed scene a Motion Prism version stores as `motion.json`.
// Coordinates are composition pixels; every frame number is an integer and ranges are half-open.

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
export type Ease = (typeof EASES)[number];

export interface MotionKey {
  /** Local to the owning scene. */
  frame: number;
  value: number;
  /** Belongs to the leaving key: it shapes the way to the next one. */
  ease: Ease;
}

export type MotionKeys = Partial<Record<TransformProperty, readonly MotionKey[]>>;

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
}

export interface TextStyle {
  font: string;
  size: number;
  weight: number;
  fill: string;
  align?: "left" | "center" | "right";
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
  fill: string;
  /** SVG path data in box-local pixels; only for `path`. */
  path?: string;
}

export type MotionLayer = TextLayer | ImageLayer | ShapeLayer;

export interface MotionShot {
  id: string;
  name: string;
  startFrame: number;
  durationFrames: number;
  layers: readonly MotionLayer[];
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
  schema: 1;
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
