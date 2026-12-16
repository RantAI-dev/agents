// The canvas fast path of spec §4: replays the engine's draw list for a live frame with Canvas 2D,
// in the same order and with the same effects as `raster.rs`. It never evaluates a scene and never
// answers geometry; paused frames, pins and posters always come from the engine. Parity with the
// engine is tier T3 (§7.7), checked by `bench/fastPathParity.ts`.

import type { Matrix } from "@rantai/motion-engine";
import type {
  Common,
  DrawList,
  DrawNode,
  Paint,
  PathCommand,
  Rect,
  Rgba,
} from "@rantai/motion-engine/drawlist";

export type Context2D = OffscreenCanvasRenderingContext2D;

/** Where the replay draws, and the scratch surfaces it isolates groups and effects on. */
export interface ReplayTarget {
  ctx: Context2D;
  /** Device pixels per composition pixel. */
  k: number;
  /** Decoded stills by asset id. */
  images: ReadonlyMap<string, CanvasImageSource>;
  /** A cleared surface the size of the target; `release` gives it back for reuse. */
  surface: () => Context2D;
  release: (ctx: Context2D) => void;
}

const IDENTITY: Matrix = [1, 0, 0, 1, 0, 0];

/** `a · b`, applying `b` first, like `Affine::multiply`. */
export function multiply(a: Matrix, b: Matrix): Matrix {
  return [
    a[0] * b[0] + a[2] * b[1],
    a[1] * b[0] + a[3] * b[1],
    a[0] * b[2] + a[2] * b[3],
    a[1] * b[2] + a[3] * b[3],
    a[0] * b[4] + a[2] * b[5] + a[4],
    a[1] * b[4] + a[3] * b[5] + a[5],
  ];
}

const scale = (k: number): Matrix => [k, 0, 0, k, 0, 0];

const BLEND: Record<string, GlobalCompositeOperation> = {
  normal: "source-over",
  multiply: "multiply",
  screen: "screen",
  overlay: "overlay",
  darken: "darken",
  lighten: "lighten",
  colorDodge: "color-dodge",
  colorBurn: "color-burn",
  hardLight: "hard-light",
  softLight: "soft-light",
  difference: "difference",
  exclusion: "exclusion",
};
const blendOf = (name: string): GlobalCompositeOperation => BLEND[name] ?? "source-over";

const css = (c: Rgba) => `rgba(${c[0]},${c[1]},${c[2]},${c[3] / 255})`;

function path2d(commands: readonly PathCommand[]): Path2D {
  const p = new Path2D();
  for (const c of commands) {
    if (c.op === "M") p.moveTo(c.to[0], c.to[1]);
    else if (c.op === "L") p.lineTo(c.to[0], c.to[1]);
    else if (c.op === "Q") p.quadraticCurveTo(c.c[0], c.c[1], c.to[0], c.to[1]);
    else if (c.op === "C") p.bezierCurveTo(c.c1[0], c.c1[1], c.c2[0], c.c2[1], c.to[0], c.to[1]);
    else p.closePath();
  }
  return p;
}

const setMatrix = (ctx: Context2D, m: Matrix) =>
  ctx.setTransform(m[0], m[1], m[2], m[3], m[4], m[5]);

function rectPath(r: Rect): Path2D {
  const p = new Path2D();
  p.rect(r[0], r[1], r[2], r[3]);
  return p;
}

/**
 * Fills `path` with `paint` under `device`. A radial gradient lives in the layer box's unit square,
 * so the path moves into that space and the gradient stretches with the box, as in `radial_into`.
 */
function fillPaint(ctx: Context2D, path: Path2D, paint: Paint, device: Matrix) {
  if (paint.kind === "radial") {
    const [left, top, w, h] = paint.box;
    if (w === 0 || h === 0) return;
    const inBox = new Path2D();
    inBox.addPath(path, new DOMMatrix([1 / w, 0, 0, 1 / h, -left / w, -top / h]));
    setMatrix(ctx, multiply(device, [w, 0, 0, h, left, top]));
    const [cx, cy] = paint.center;
    const g = ctx.createRadialGradient(cx, cy, 0, cx, cy, Math.max(paint.radius, 1e-12));
    for (const s of paint.stops) g.addColorStop(Math.min(1, Math.max(0, s.offset)), css(s.color));
    ctx.fillStyle = g;
    ctx.fill(inBox, "nonzero");
    return;
  }
  setMatrix(ctx, device);
  if (paint.kind === "color") ctx.fillStyle = css(paint.color);
  else {
    const g = ctx.createLinearGradient(paint.from[0], paint.from[1], paint.to[0], paint.to[1]);
    for (const s of paint.stops) g.addColorStop(Math.min(1, Math.max(0, s.offset)), css(s.color));
    ctx.fillStyle = g;
  }
  ctx.fill(path, "nonzero");
}

/** Draws one node's own pixels with `opacity` and `blend`, no isolation, as `draw_fill` and friends do. */
function paintShape(
  t: ReplayTarget,
  ctx: Context2D,
  node: DrawNode,
  root: Matrix,
  opacity: number,
  blend: string,
) {
  ctx.globalAlpha = Math.min(1, Math.max(0, opacity));
  ctx.globalCompositeOperation = blendOf(blend);
  if (node.type === "group" || node.type === "transition") return;
  const device = multiply(multiply(scale(t.k), root), node.world);
  if (node.type === "fill") fillPaint(ctx, path2d(node.path), node.paint, device);
  else if (node.type === "stroke") {
    const s = node.stroke;
    setMatrix(ctx, device);
    ctx.strokeStyle = css(s.color);
    ctx.lineWidth = s.width;
    ctx.lineJoin = s.join === "round" ? "round" : s.join === "bevel" ? "bevel" : "miter";
    ctx.lineCap = s.cap === "round" ? "round" : s.cap === "square" ? "square" : "butt";
    ctx.miterLimit = 4;
    ctx.setLineDash(s.dash.length >= 2 ? s.dash : []);
    ctx.lineDashOffset = s.dashOffset;
    ctx.stroke(path2d(node.path));
    ctx.setLineDash([]);
  } else if (node.type === "glyphs") {
    for (const o of node.outlines) {
      const unitOpacity = node.unitOpacities[o.unit] ?? 1;
      const alpha = Math.min(1, Math.max(0, opacity * unitOpacity));
      if (alpha <= 0) continue;
      ctx.globalAlpha = alpha;
      fillPaint(
        ctx,
        path2d(o.path),
        node.paint,
        multiply(device, node.unitTransforms[o.unit] ?? IDENTITY),
      );
    }
  } else if (node.type === "image") {
    const image = t.images.get(node.assetId);
    // The engine fails the frame on a missing still; the fast path never draws a stand-in.
    if (!image) throw new Error("asset_unavailable");
    const [sx, sy, sw, sh] = node.src;
    const [dx, dy, dw, dh] = node.dst;
    if (sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0) return;
    setMatrix(ctx, device);
    ctx.save();
    const r = node.radius;
    const clip = new Path2D();
    clip.roundRect(dx, dy, dw, dh, [r[0], r[1], r[2], r[3]]);
    ctx.clip(clip);
    ctx.imageSmoothingEnabled = true;
    ctx.imageSmoothingQuality = "low";
    ctx.drawImage(image, sx, sy, sw, sh, dx, dy, dw, dh);
    ctx.restore();
  }
}

function resetState(ctx: Context2D) {
  ctx.setTransform(1, 0, 0, 1, 0, 0);
  ctx.globalAlpha = 1;
  ctx.globalCompositeOperation = "source-over";
  ctx.filter = "none";
}

/** Draws `source` onto `target` 1:1 with `alpha`, `op` and an optional CSS filter. */
function composite(
  target: Context2D,
  source: Context2D,
  alpha = 1,
  op: GlobalCompositeOperation = "source-over",
  filter = "none",
) {
  resetState(target);
  target.globalAlpha = alpha;
  target.globalCompositeOperation = op;
  target.filter = filter;
  target.drawImage(source.canvas, 0, 0);
  resetState(target);
}

function isPassThroughGroup(node: Extract<DrawNode, { type: "group" }>): boolean {
  const normal = (nodes: DrawNode[]): boolean =>
    nodes.every((n) =>
      n.type === "transition"
        ? false
        : n.type === "group"
          ? n.blend === "normal" && normal(n.children)
          : n.blend === "normal",
    );
  return (
    node.blur <= 0 &&
    !node.shadow &&
    !node.mask &&
    !node.clip &&
    node.opacity >= 1 &&
    node.blend === "normal" &&
    normal(node.children)
  );
}

/** Blur, then a drop shadow of the blurred alpha beneath it: the order `render_node` applies them. */
function effectFilter(c: Common, k: number): string {
  const parts: string[] = [];
  if (c.blur > 0) parts.push(`blur(${c.blur * k}px)`);
  if (c.shadow) {
    const s = c.shadow;
    parts.push(
      `drop-shadow(${s.offsetX * k}px ${s.offsetY * k}px ${s.blur * k}px ${css(s.color)})`,
    );
  }
  return parts.length ? parts.join(" ") : "none";
}

function drawNode(t: ReplayTarget, ctx: Context2D, node: DrawNode, root: Matrix) {
  if (node.type === "transition") {
    const out = t.surface();
    const inc = t.surface();
    drawList(t, out, node.outgoing, root);
    drawList(t, inc, node.incoming, root);
    const result = t.surface();
    composite(result, out);
    if (node.kind === "fade")
      composite(result, inc, Math.min(1, Math.max(0, node.fadeOpacity ?? node.progress)));
    else if (node.kind === "wipe" && node.reveal) {
      const r = node.reveal;
      resetState(result);
      result.save();
      result.setTransform(t.k, 0, 0, t.k, 0, 0);
      result.clip(rectPath(r));
      result.setTransform(1, 0, 0, 1, 0, 0);
      result.drawImage(inc.canvas, 0, 0);
      result.restore();
    } else composite(result, inc);
    composite(ctx, result);
    for (const s of [out, inc, result]) t.release(s);
    return;
  }
  if (node.type === "group" && isPassThroughGroup(node)) {
    for (const child of node.children) drawNode(t, ctx, child, root);
    return;
  }
  const direct = node.type !== "group" && node.blur <= 0 && !node.shadow && !node.mask;
  if (direct) {
    paintShape(t, ctx, node, root, node.opacity, node.blend);
    resetState(ctx);
    return;
  }
  // Isolate: draw at full opacity, then clip, blur, shadow, mask, opacity and blend, in that order.
  const layer = t.surface();
  if (node.type === "group") {
    for (const child of node.children) drawNode(t, layer, child, root);
    if (node.clip) {
      resetState(layer);
      setMatrix(layer, multiply(multiply(scale(t.k), root), node.world));
      layer.globalCompositeOperation = "destination-in";
      layer.fillStyle = "#000";
      layer.fill(rectPath(node.clip));
      resetState(layer);
    }
  } else {
    paintShape(t, layer, node, root, 1, "normal");
    resetState(layer);
  }
  let shaped = layer;
  const filter = effectFilter(node, t.k);
  if (filter !== "none") {
    shaped = t.surface();
    composite(shaped, layer, 1, "source-over", filter);
  }
  if (node.mask) {
    const mask = t.surface();
    drawNode(t, mask, node.mask.source, root);
    composite(shaped, mask, 1, node.mask.inverted ? "destination-out" : "destination-in");
    t.release(mask);
  }
  composite(ctx, shaped, Math.min(1, Math.max(0, node.opacity)), blendOf(node.blend));
  if (shaped !== layer) t.release(shaped);
  t.release(layer);
}

function drawList(t: ReplayTarget, ctx: Context2D, list: DrawList, root: Matrix) {
  const r = multiply(root, list.rootTransform);
  for (const node of list.nodes) drawNode(t, ctx, node, r);
}

/** Paints one frame's draw list over the whole target; the list's background fill makes it opaque. */
export function replayFrame(t: ReplayTarget, list: DrawList): void {
  resetState(t.ctx);
  t.ctx.clearRect(0, 0, t.ctx.canvas.width, t.ctx.canvas.height);
  drawList(t, t.ctx, list, IDENTITY);
  resetState(t.ctx);
}

/** A reusable pool of scratch surfaces the size of `width × height`. */
export function surfacePool(width: number, height: number) {
  const free: Context2D[] = [];
  return {
    surface(): Context2D {
      const ctx = free.pop() ?? new OffscreenCanvas(width, height).getContext("2d");
      if (!ctx) throw new Error("paint_failed");
      resetState(ctx);
      ctx.clearRect(0, 0, width, height);
      return ctx;
    },
    release(ctx: Context2D) {
      free.push(ctx);
    },
  };
}

/**
 * Whether this realm's canvas really applies CSS filters. Some engines keep `ctx.filter` but never
 * draw it, which would silently drop every blur and shadow; there the fast path stays off.
 */
export function canvasFiltersWork(): boolean {
  if (typeof OffscreenCanvas === "undefined") return false;
  const ctx = new OffscreenCanvas(16, 16).getContext("2d");
  if (!ctx) return false;
  ctx.filter = "blur(2px)";
  ctx.fillRect(6, 6, 4, 4);
  return (ctx.getImageData(4, 8, 1, 1).data[3] ?? 0) > 0;
}
