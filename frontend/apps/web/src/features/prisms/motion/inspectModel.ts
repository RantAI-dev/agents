// Direct edits from the inspector (spec §3, §11.14): typed allowlist operations, one per field, and
// a local preview of them. The preview only sets the fields each operation names; on Save the
// server applies the same list with `agents_motion::apply_operations` and validates the result.

import type {
  Ease,
  EasePreset,
  MotionKey,
  MotionLayer,
  MotionScene,
  MotionShot,
  TransformProperty,
} from "./scene";

export type EditOp =
  | { op: "replaceText"; sceneId: string; layerId: string; text: string }
  | { op: "setStyle"; sceneId: string; layerId: string; property: string; value: unknown }
  | {
      op: "replaceKeys";
      sceneId: string;
      layerId: string;
      property: TransformProperty;
      keys: MotionKey[];
    }
  | { op: "setShotDuration"; sceneId: string; durationFrames: number };

/** Operations that change more than one layer's look; each needs its own approval (§11.14). */
export const GATED_OPS = ["setShotDuration", "replaceApprovedAsset", "setParent"] as const;
export const isGated = (op: EditOp) => (GATED_OPS as readonly string[]).includes(op.op);

export type EditGroup = "text" | "style" | "motion" | "shot";

export const FONTS = [
  { value: "brand-sans", label: "Sans" },
  { value: "brand-serif", label: "Serif" },
  { value: "brand-mono", label: "Mono" },
] as const;
export const WEIGHTS = [300, 400, 500, 600, 700, 800, 900] as const;

/** One field per key: a later edit of the same field replaces the earlier one. */
export function opKey(op: EditOp): string {
  if (op.op === "setShotDuration") return `${op.op}:${op.sceneId}`;
  if (op.op === "replaceText") return `${op.op}:${op.layerId}`;
  return `${op.op}:${op.layerId}:${op.property}`;
}

export function upsert(ops: readonly EditOp[], next: EditOp): EditOp[] {
  const key = opKey(next);
  const at = ops.findIndex((o) => opKey(o) === key);
  if (at < 0) return [...ops, next];
  return ops.map((o, i) => (i === at ? next : o));
}

export interface Located {
  shot: MotionShot;
  layer: MotionLayer;
}

export function locate(scene: MotionScene, layerId: string): Located | null {
  for (const shot of scene.scenes) {
    const layer = shot.layers.find((l) => l.id === layerId);
    if (layer) return { shot, layer };
  }
  return null;
}

/** The property groups a layer offers, one shown at a time. */
export function groupsFor(layer: MotionLayer): EditGroup[] {
  const groups: EditGroup[] = [];
  if (layer.type === "text") groups.push("text");
  if (layer.type === "text" || layer.type === "shape") groups.push("style");
  if (Object.keys(layer.keys ?? {}).some((k) => k !== "blur")) groups.push("motion");
  groups.push("shot");
  return groups;
}

/** Where an edit is undone and listed: "Text · Headline". */
export function opLabel(op: EditOp, scene: MotionScene): string {
  if (op.op === "setShotDuration") {
    const shot = scene.scenes.find((s) => s.id === op.sceneId);
    return `Shot length · ${shot?.name ?? op.sceneId}`;
  }
  const name = locate(scene, op.layerId)?.layer.name.trim() || op.layerId;
  if (op.op === "replaceText") return `Text · ${name}`;
  if (op.op === "replaceKeys") return `${KEY_LABELS[op.property]} timing · ${name}`;
  return `${STYLE_LABELS[op.property] ?? op.property} · ${name}`;
}

export const KEY_LABELS: Record<TransformProperty, string> = {
  translateX: "Horizontal position",
  translateY: "Vertical position",
  scaleX: "Width scale",
  scaleY: "Height scale",
  rotation: "Rotation",
  opacity: "Opacity",
};

const STYLE_LABELS: Record<string, string> = {
  "style.font": "Font",
  "style.size": "Text size",
  "style.weight": "Weight",
  "style.fill": "Text color",
  "style.align": "Alignment",
  fill: "Fill",
};

export const EASE_LABELS: Record<string, string> = {
  linear: "Linear",
  hold: "Hold",
  outCubic: "Ease out",
  inOutCubic: "Ease in and out",
};

export const isPreset = (ease: Ease): ease is EasePreset =>
  typeof ease === "string" && ease in EASE_LABELS;

function setPath(layer: MotionLayer, property: string, value: unknown): MotionLayer {
  if (property.startsWith("style.") && layer.type === "text") {
    return { ...layer, style: { ...layer.style, [property.slice(6)]: value } };
  }
  return { ...layer, [property]: value } as MotionLayer;
}

function applyOne(scene: MotionScene, op: EditOp): MotionScene {
  if (op.op === "setShotDuration") {
    const at = scene.scenes.findIndex((s) => s.id === op.sceneId);
    const shot = scene.scenes[at];
    if (!shot) return scene;
    const delta = op.durationFrames - shot.durationFrames;
    return {
      ...scene,
      durationFrames: scene.durationFrames + delta,
      scenes: scene.scenes.map((s, i) =>
        i === at
          ? { ...s, durationFrames: op.durationFrames }
          : i > at
            ? { ...s, startFrame: s.startFrame + delta }
            : s,
      ),
    };
  }
  return {
    ...scene,
    scenes: scene.scenes.map((shot) =>
      shot.id !== op.sceneId
        ? shot
        : {
            ...shot,
            layers: shot.layers.map((layer) => {
              if (layer.id !== op.layerId) return layer;
              if (op.op === "replaceText" && layer.type === "text") {
                return { ...layer, text: op.text };
              }
              if (op.op === "replaceKeys") {
                return { ...layer, keys: { ...layer.keys, [op.property]: op.keys } };
              }
              if (op.op === "setStyle") return setPath(layer, op.property, op.value);
              return layer;
            }),
          },
    ),
  };
}

/** The scene with the pending edits, for the player to preview; the engine checks it first. */
export function applyLocal(scene: MotionScene, ops: readonly EditOp[]): MotionScene {
  return ops.reduce(applyOne, scene);
}

/** The approvals a save must send, in the server's names. */
export function approvalsNeeded(ops: readonly EditOp[]): string[] {
  return [...new Set(ops.filter(isGated).map((o) => o.op))];
}
