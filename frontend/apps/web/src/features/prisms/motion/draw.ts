// Paints one film frame on a 2D canvas from the evaluator's poses. Nothing in a scene runs: text
// goes through fillText, shapes through Path2D, and images come from authorized file URLs.

import { placedLayers } from "./evaluate";
import type { MotionAsset, MotionLayer, MotionScene, TextLayer } from "./scene";

/** A decoded asset, or null when it could not be loaded and a placeholder stands in. */
export type AssetImages = ReadonlyMap<string, CanvasImageSource | null>;

const SANS = 'Geist, "Inter", system-ui, sans-serif';
const SERIF = 'Georgia, "Times New Roman", serif';
const MONO = '"Geist Mono", ui-monospace, monospace';

/** Brand fonts resolve from the design snapshot in a later milestone; these are the fallbacks. */
export function fontFamily(font: string): string {
  const f = font.toLowerCase();
  if (f.includes("mono")) return MONO;
  if (f.includes("serif") && !f.includes("sans")) return SERIF;
  return SANS;
}

/** Greedy word wrap to the box width; a word longer than the box keeps its own line. */
export function wrapText(text: string, width: number, measure: (s: string) => number): string[] {
  const lines: string[] = [];
  for (const paragraph of text.split("\n")) {
    let line = "";
    for (const word of paragraph.split(/\s+/).filter(Boolean)) {
      const next = line ? `${line} ${word}` : word;
      if (line && measure(next) > width) {
        lines.push(line);
        line = word;
      } else line = next;
    }
    lines.push(line);
  }
  return lines;
}

function drawText(ctx: CanvasRenderingContext2D, layer: TextLayer) {
  const [left, top, width] = layer.box;
  const { style } = layer;
  ctx.font = `${style.weight} ${style.size}px ${fontFamily(style.font)}`;
  ctx.fillStyle = style.fill;
  ctx.textBaseline = "top";
  const align = style.align ?? "left";
  ctx.textAlign = align;
  const x = align === "left" ? left : align === "right" ? left + width : left + width / 2;
  const lineHeight = style.size * 1.12;
  wrapText(layer.text, width, (s) => ctx.measureText(s).width).forEach((line, i) => {
    ctx.fillText(line, x, top + i * lineHeight);
  });
}

function drawPlaceholder(ctx: CanvasRenderingContext2D, layer: MotionLayer, scale: number) {
  const [left, top, width, height] = layer.box;
  ctx.fillStyle = "rgba(20, 24, 28, 0.08)";
  ctx.fillRect(left, top, width, height);
  ctx.strokeStyle = "rgba(20, 24, 28, 0.35)";
  ctx.lineWidth = 1.5 / scale;
  ctx.setLineDash([8 / scale, 6 / scale]);
  ctx.strokeRect(left, top, width, height);
  ctx.setLineDash([]);
  ctx.fillStyle = "rgba(20, 24, 28, 0.7)";
  ctx.font = `600 ${Math.max(12 / scale, Math.min(28, height / 8))}px ${SANS}`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.fillText(layer.name, left + width / 2, top + height / 2, width * 0.9);
}

/** Fit inside the box, centred, keeping the intrinsic aspect ratio. */
function drawImage(
  ctx: CanvasRenderingContext2D,
  layer: MotionLayer,
  image: CanvasImageSource,
  asset: MotionAsset,
) {
  const [left, top, width, height] = layer.box;
  const k = Math.min(width / asset.width, height / asset.height);
  const w = asset.width * k;
  const h = asset.height * k;
  ctx.drawImage(image, left + (width - w) / 2, top + (height - h) / 2, w, h);
}

function drawLayer(
  ctx: CanvasRenderingContext2D,
  scene: MotionScene,
  layer: MotionLayer,
  images: AssetImages,
  scale: number,
) {
  const [left, top, width, height] = layer.box;
  switch (layer.type) {
    case "text":
      drawText(ctx, layer);
      return;
    case "image": {
      const asset = scene.assets.find((a) => a.id === layer.asset);
      const image = images.get(layer.asset);
      if (asset && image) drawImage(ctx, layer, image, asset);
      else drawPlaceholder(ctx, layer, scale);
      return;
    }
    case "shape":
      ctx.fillStyle = layer.fill;
      if (layer.shape === "rect") {
        ctx.fillRect(left, top, width, height);
      } else if (layer.shape === "ellipse") {
        ctx.beginPath();
        ctx.ellipse(left + width / 2, top + height / 2, width / 2, height / 2, 0, 0, Math.PI * 2);
        ctx.fill();
      } else if (layer.path) {
        ctx.translate(left, top);
        ctx.fill(new Path2D(layer.path));
      }
  }
}

/**
 * Draws `frame` onto a canvas whose backing store is `scale` device pixels per composition pixel.
 * The canvas is the stage, so content outside it is clipped as the schema requires.
 */
export function paintFrame(
  ctx: CanvasRenderingContext2D,
  scene: MotionScene,
  frame: number,
  images: AssetImages,
  scale: number,
) {
  ctx.setTransform(scale, 0, 0, scale, 0, 0);
  ctx.globalAlpha = 1;
  ctx.fillStyle = scene.background;
  ctx.fillRect(0, 0, scene.width, scene.height);
  for (const { layer, pose, matrix } of placedLayers(scene, frame)) {
    if (pose.opacity <= 0) continue;
    ctx.save();
    ctx.globalAlpha = pose.opacity;
    ctx.transform(matrix.a, matrix.b, matrix.c, matrix.d, matrix.e, matrix.f);
    drawLayer(ctx, scene, layer, images, scale);
    ctx.restore();
  }
}

/** Canvas text does not ask for a web font by itself, so the fonts the scene names load first. */
export async function loadFonts(scene: MotionScene): Promise<void> {
  const fonts = typeof document === "undefined" ? undefined : document.fonts;
  if (!fonts) return;
  const wanted = new Set<string>();
  for (const shot of scene.scenes) {
    for (const layer of shot.layers) {
      if (layer.type === "text") {
        wanted.add(`${layer.style.weight} ${layer.style.size}px ${fontFamily(layer.style.font)}`);
      }
    }
  }
  // A font that fails to load leaves the fallback in the stack, which still draws.
  await Promise.all([...wanted].map((f) => fonts.load(f).catch(() => undefined)));
}

/** Decodes every asset through the app's authorized file URL; a failure becomes a placeholder. */
export async function loadAssetImages(
  scene: MotionScene,
  fileUrl: (fileId: string) => string,
): Promise<Map<string, CanvasImageSource | null>> {
  const out = new Map<string, CanvasImageSource | null>();
  await Promise.all(
    scene.assets.map(async (asset) => {
      try {
        const img = new Image();
        img.decoding = "async";
        img.src = fileUrl(asset.fileId);
        await img.decode();
        out.set(asset.id, img);
      } catch {
        out.set(asset.id, null);
      }
    }),
  );
  return out;
}
