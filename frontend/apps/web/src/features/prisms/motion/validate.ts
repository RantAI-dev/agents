// The web mirror of the schema 1 validator in agents-prism. Both run the cases in
// `tests/fixtures/motion-scenes.json` and must report the same first defect for each.

import {
  EASES,
  MAX_FRAMES,
  MIN_FRAMES,
  MOTION_FORMATS,
  MOTION_FPS,
  type MotionScene,
  TRANSFORM_PROPERTIES,
} from "./scene";

export type MotionErrorCode =
  | "schema_unsupported"
  | "fps_unsupported"
  | "duration_out_of_range"
  | "size_unsupported"
  | "scenes_not_contiguous"
  | "too_many_scenes"
  | "too_many_layers"
  | "too_many_keys"
  | "scene_too_large"
  | "invalid_id"
  | "duplicate_id"
  | "layer_outside_scene"
  | "keys_not_increasing"
  | "unknown_property"
  | "unknown_ease"
  | "unknown_field"
  | "opacity_out_of_range"
  | "invalid_box"
  | "invalid_transform"
  | "unknown_layer_type"
  | "unknown_shape"
  | "asset_not_found"
  | "asset_unsupported"
  | "invalid_color"
  | "invalid_path";

export type MotionValidation =
  | { ok: true; scene: MotionScene }
  | { ok: false; code: MotionErrorCode; path: string };

/** A body that is not JSON at all; it never reaches the schema checks. */
export type MotionParse = MotionValidation | { ok: false; code: "invalid_json"; path: "" };

const MAX_SCENES = 24;
const MAX_LAYERS = 200;
const MAX_KEYS = 128;
const MAX_SCENE_BYTES = 512 * 1024;
const MAX_ASSET_BYTES = 50 * 1024 * 1024;
const MAX_PIXELS = 16_000_000;
const MAX_PATH_BYTES = 8 * 1024;
const ID = /^[a-z][a-z0-9_-]{0,63}$/;
const COLOR = /^#[0-9a-f]{6}$/i;
const PATH_DATA = /^[MLHVCSQTAZmlhvcsqtaz0-9 ,.eE-]*$/;
const HASH = /^sha256:[0-9a-f]{64}$/;
const MIMES = new Set(["image/png", "image/jpeg", "image/webp"]);
const ROOT_FIELDS = [
  "schema",
  "width",
  "height",
  "fps",
  "durationFrames",
  "background",
  "seed",
  "assets",
  "scenes",
];
const ASSET_FIELDS = ["id", "fileId", "hash", "mime", "bytes", "width", "height"];
const SHOT_FIELDS = ["id", "name", "startFrame", "durationFrames", "layers"];
const LAYER_FIELDS = ["id", "type", "name", "z", "inFrame", "outFrameExclusive", "box", "keys"];
const TYPE_FIELDS: Record<string, readonly string[]> = {
  text: ["text", "style"],
  image: ["asset"],
  shape: ["shape", "fill", "path"],
};
const STYLE_FIELDS = ["font", "size", "weight", "fill", "align"];
const KEY_FIELDS = ["frame", "value", "ease"];

type Json = Record<string, unknown>;
type Fail = { ok: false; code: MotionErrorCode; path: string };

const fail = (code: MotionErrorCode, path: string): Fail => ({ ok: false, code, path });
const isObject = (v: unknown): v is Json =>
  typeof v === "object" && v !== null && !Array.isArray(v);
const isInt = (v: unknown): v is number => typeof v === "number" && Number.isSafeInteger(v);
const isNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isText = (v: unknown): v is string => typeof v === "string";

/** Every key must be allowed; required ones must be present. Missing or extra is `unknown_field`. */
function fields(o: Json, allowed: readonly string[], required: readonly string[], path: string) {
  for (const k of Object.keys(o))
    if (!allowed.includes(k)) return fail("unknown_field", at(path, k));
  for (const k of required) if (!(k in o)) return fail("unknown_field", at(path, k));
  return null;
}

function at(path: string, key: string | number): string {
  if (typeof key === "number") return `${path}[${key}]`;
  return path ? `${path}.${key}` : key;
}

/** Parses and validates a stored body: size first, then JSON, then the schema. */
export function parseMotion(body: string): MotionParse {
  if (new TextEncoder().encode(body).byteLength > MAX_SCENE_BYTES) {
    return fail("scene_too_large", "");
  }
  let value: unknown;
  try {
    value = JSON.parse(body);
  } catch {
    return { ok: false, code: "invalid_json", path: "" };
  }
  return validateScene(value);
}

export function validateScene(value: unknown): MotionValidation {
  if (!isObject(value)) return fail("schema_unsupported", "");
  if (value.schema !== 1) return fail("schema_unsupported", "schema");
  const shape = fields(value, ROOT_FIELDS, ROOT_FIELDS, "");
  if (shape) return shape;
  if (value.fps !== MOTION_FPS) return fail("fps_unsupported", "fps");
  if (!MOTION_FORMATS.some((f) => f.width === value.width && f.height === value.height)) {
    return fail("size_unsupported", "width");
  }
  const total = value.durationFrames;
  if (!isInt(total) || total < MIN_FRAMES || total > MAX_FRAMES) {
    return fail("duration_out_of_range", "durationFrames");
  }
  if (!isText(value.background) || !COLOR.test(value.background)) {
    return fail("invalid_color", "background");
  }
  if (!isInt(value.seed)) return fail("unknown_field", "seed");
  if (new TextEncoder().encode(JSON.stringify(value)).byteLength > MAX_SCENE_BYTES) {
    return fail("scene_too_large", "");
  }
  const assetIds = new Set<string>();
  const assets = checkAssets(value.assets, assetIds);
  if (assets) return assets;
  const shots = checkShots(value.scenes, total, assetIds);
  if (shots) return shots;
  return { ok: true, scene: value as unknown as MotionScene };
}

function checkAssets(assets: unknown, ids: Set<string>): Fail | null {
  if (!Array.isArray(assets)) return fail("unknown_field", "assets");
  let bytes = 0;
  for (const [i, a] of assets.entries()) {
    const path = at("assets", i);
    if (!isObject(a)) return fail("unknown_field", path);
    const shape = fields(a, ASSET_FIELDS, ASSET_FIELDS, path);
    if (shape) return shape;
    if (!isText(a.id) || !ID.test(a.id)) return fail("invalid_id", at(path, "id"));
    if (ids.has(a.id)) return fail("duplicate_id", at(path, "id"));
    ids.add(a.id);
    if (!isText(a.fileId) || a.fileId.trim() === "")
      return fail("unknown_field", at(path, "fileId"));
    if (!isText(a.mime) || !MIMES.has(a.mime)) return fail("asset_unsupported", at(path, "mime"));
    if (!isText(a.hash) || !HASH.test(a.hash)) return fail("asset_unsupported", at(path, "hash"));
    for (const k of ["bytes", "width", "height"] as const) {
      const n = a[k];
      if (!isInt(n) || n <= 0) return fail("asset_unsupported", at(path, k));
    }
    if ((a.width as number) * (a.height as number) > MAX_PIXELS) {
      return fail("asset_unsupported", at(path, "width"));
    }
    bytes += a.bytes as number;
    if (bytes > MAX_ASSET_BYTES) return fail("asset_unsupported", at(path, "bytes"));
  }
  return null;
}

function checkShots(shots: unknown, total: number, assetIds: Set<string>): Fail | null {
  if (!Array.isArray(shots)) return fail("unknown_field", "scenes");
  if (shots.length > MAX_SCENES) return fail("too_many_scenes", "scenes");
  let layerCount = 0;
  for (const s of shots) if (isObject(s) && Array.isArray(s.layers)) layerCount += s.layers.length;
  if (layerCount > MAX_LAYERS) return fail("too_many_layers", "scenes");
  const shotIds = new Set<string>();
  const layerIds = new Set<string>();
  let next = 0;
  for (const [i, s] of shots.entries()) {
    const path = at("scenes", i);
    if (!isObject(s)) return fail("unknown_field", path);
    const shape = fields(s, SHOT_FIELDS, SHOT_FIELDS, path);
    if (shape) return shape;
    if (!isText(s.id) || !ID.test(s.id)) return fail("invalid_id", at(path, "id"));
    if (shotIds.has(s.id)) return fail("duplicate_id", at(path, "id"));
    shotIds.add(s.id);
    if (!isText(s.name)) return fail("unknown_field", at(path, "name"));
    if (s.startFrame !== next) return fail("scenes_not_contiguous", at(path, "startFrame"));
    if (!isInt(s.durationFrames) || s.durationFrames < 1) {
      return fail("scenes_not_contiguous", at(path, "durationFrames"));
    }
    next += s.durationFrames;
    if (!Array.isArray(s.layers)) return fail("unknown_field", at(path, "layers"));
    for (const [j, layer] of s.layers.entries()) {
      const bad = checkLayer(
        layer,
        at(at(path, "layers"), j),
        s.durationFrames,
        layerIds,
        assetIds,
      );
      if (bad) return bad;
    }
  }
  if (shots.length === 0 || next !== total) return fail("scenes_not_contiguous", "scenes");
  return null;
}

function checkLayer(
  layer: unknown,
  path: string,
  shotFrames: number,
  layerIds: Set<string>,
  assetIds: Set<string>,
): Fail | null {
  if (!isObject(layer)) return fail("unknown_field", path);
  const typeFields = isText(layer.type) ? TYPE_FIELDS[layer.type] : undefined;
  if (!typeFields || !Object.hasOwn(TYPE_FIELDS, layer.type as string)) {
    return fail("unknown_layer_type", at(path, "type"));
  }
  const required = LAYER_FIELDS.filter((k) => k !== "keys").concat(
    typeFields.filter((k) => k !== "path"),
  );
  const shape = fields(layer, [...LAYER_FIELDS, ...typeFields], required, path);
  if (shape) return shape;
  if (!isText(layer.id) || !ID.test(layer.id)) return fail("invalid_id", at(path, "id"));
  if (layerIds.has(layer.id)) return fail("duplicate_id", at(path, "id"));
  layerIds.add(layer.id);
  if (!isText(layer.name)) return fail("unknown_field", at(path, "name"));
  if (!isInt(layer.z)) return fail("unknown_field", at(path, "z"));
  const { inFrame, outFrameExclusive: out } = layer;
  if (!isInt(inFrame) || inFrame < 0) return fail("layer_outside_scene", at(path, "inFrame"));
  if (!isInt(out) || out <= inFrame || out > shotFrames) {
    return fail("layer_outside_scene", at(path, "outFrameExclusive"));
  }
  const box = layer.box;
  if (!Array.isArray(box) || box.length !== 4 || !box.every(isNum)) {
    return fail("invalid_box", at(path, "box"));
  }
  if ((box[2] as number) <= 0 || (box[3] as number) <= 0)
    return fail("invalid_box", at(path, "box"));
  const own = checkContent(layer, path, assetIds);
  if (own) return own;
  return layer.keys === undefined ? null : checkKeys(layer.keys, at(path, "keys"), shotFrames);
}

function checkContent(layer: Json, path: string, assetIds: Set<string>): Fail | null {
  switch (layer.type) {
    case "text": {
      if (!isText(layer.text)) return fail("unknown_field", at(path, "text"));
      const style = layer.style;
      const sp = at(path, "style");
      if (!isObject(style)) return fail("unknown_field", sp);
      const shape = fields(style, STYLE_FIELDS, ["font", "size", "weight", "fill"], sp);
      if (shape) return shape;
      if (!isText(style.font)) return fail("unknown_field", at(sp, "font"));
      if (!isNum(style.size) || style.size <= 0) return fail("unknown_field", at(sp, "size"));
      if (!isInt(style.weight) || style.weight < 1 || style.weight > 1000) {
        return fail("unknown_field", at(sp, "weight"));
      }
      if (!isText(style.fill) || !COLOR.test(style.fill))
        return fail("invalid_color", at(sp, "fill"));
      if (
        style.align !== undefined &&
        !["left", "center", "right"].includes(style.align as string)
      ) {
        return fail("unknown_field", at(sp, "align"));
      }
      return null;
    }
    case "image":
      if (!isText(layer.asset) || !assetIds.has(layer.asset)) {
        return fail("asset_not_found", at(path, "asset"));
      }
      return null;
    default: {
      if (!["rect", "ellipse", "path"].includes(layer.shape as string)) {
        return fail("unknown_shape", at(path, "shape"));
      }
      if (!isText(layer.fill) || !COLOR.test(layer.fill))
        return fail("invalid_color", at(path, "fill"));
      if (layer.shape !== "path") {
        return layer.path === undefined ? null : fail("unknown_field", at(path, "path"));
      }
      const d = layer.path;
      if (
        !isText(d) ||
        d.trim() === "" ||
        !PATH_DATA.test(d) ||
        new TextEncoder().encode(d).byteLength > MAX_PATH_BYTES
      ) {
        return fail("invalid_path", at(path, "path"));
      }
      return null;
    }
  }
}

function checkKeys(keys: unknown, path: string, shotFrames: number): Fail | null {
  if (!isObject(keys)) return fail("unknown_field", path);
  for (const [prop, list] of Object.entries(keys)) {
    const pp = at(path, prop);
    if (!(TRANSFORM_PROPERTIES as readonly string[]).includes(prop)) {
      return fail("unknown_property", pp);
    }
    if (!Array.isArray(list)) return fail("unknown_field", pp);
    if (list.length > MAX_KEYS) return fail("too_many_keys", pp);
    let last = -1;
    for (const [i, key] of list.entries()) {
      const kp = at(pp, i);
      if (!isObject(key)) return fail("unknown_field", kp);
      const shape = fields(key, KEY_FIELDS, KEY_FIELDS, kp);
      if (shape) return shape;
      if (!isInt(key.frame) || key.frame < 0 || key.frame >= shotFrames) {
        return fail("layer_outside_scene", at(kp, "frame"));
      }
      if (key.frame <= last) return fail("keys_not_increasing", at(kp, "frame"));
      last = key.frame;
      if (!(EASES as readonly unknown[]).includes(key.ease))
        return fail("unknown_ease", at(kp, "ease"));
      if (!isNum(key.value)) return fail("unknown_field", at(kp, "value"));
      if (prop === "opacity" && (key.value < 0 || key.value > 1)) {
        return fail("opacity_out_of_range", at(kp, "value"));
      }
      // Every schema 1 layer is selectable, so a zero scale would leave no geometry to pin.
      if ((prop === "scaleX" || prop === "scaleY") && key.value === 0) {
        return fail("invalid_transform", at(kp, "value"));
      }
    }
  }
  return null;
}
