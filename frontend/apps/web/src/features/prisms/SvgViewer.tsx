import { Button, cx } from "@rantai/ui";
import { useState } from "react";
import { downloadBlob, downloadText, svgToPngBlob } from "./canvasFiles";
import { CanvasGlyph } from "./canvasGlyphs";
import { fileBase, svgDataUrl, svgSize } from "./prismRuntime";

export type SvgSurface = "checker" | "light" | "dark";
export type SvgZoom = "fit" | number;

const STEPS = [0.25, 0.5, 0.75, 1, 1.5, 2, 3, 4];
const SURFACES: readonly { id: SvgSurface; label: string }[] = [
  { id: "checker", label: "Checkerboard" },
  { id: "light", label: "Light" },
  { id: "dark", label: "Dark" },
];

/** The next zoom step in `dir`, starting from 100% when the viewer is fitted. */
export function zoomStep(zoom: SvgZoom, dir: 1 | -1): number {
  const current = zoom === "fit" ? 1 : zoom;
  if (dir > 0) return STEPS.find((s) => s > current + 1e-6) ?? (STEPS.at(-1) as number);
  return [...STEPS].reverse().find((s) => s < current - 1e-6) ?? (STEPS[0] as number);
}

export interface SvgViewerProps {
  svg: string;
  title: string;
  /** Device width from the canvas viewport toggle; null fills the pane. */
  width?: number | null;
  initialZoom?: SvgZoom;
  initialSurface?: SvgSurface;
}

/**
 * Renders the SVG as an image: an `<img>` never runs the SVG's scripts or loads its links, so
 * an untrusted graphic stays inert however it was written.
 */
export function SvgViewer({
  svg,
  title,
  width = null,
  initialZoom = "fit",
  initialSurface = "checker",
}: SvgViewerProps) {
  const [zoom, setZoom] = useState<SvgZoom>(initialZoom);
  const [surface, setSurface] = useState<SvgSurface>(initialSurface);
  const [pngFailed, setPngFailed] = useState(false);
  const natural = svgSize(svg);
  const valid = /<svg[\s>]/i.test(svg);
  // An SVG with only a viewBox has no width of its own, so as an image it would be 0 pixels wide.
  const ratio = natural.width / natural.height;
  const style =
    zoom === "fit"
      ? {
          width: `min(${natural.width}px, calc((100vh - 220px) * ${ratio}))`,
          aspectRatio: `${natural.width} / ${natural.height}`,
        }
      : { width: `${natural.width * zoom}px`, height: `${natural.height * zoom}px` };

  return (
    <div className="pc-svg">
      <div className="pc-svg__bar">
        <fieldset className="pc-seg">
          <legend className="sr-only">Zoom</legend>
          <Button
            size="sm"
            variant="ghost"
            iconOnly
            aria-label="Zoom out"
            icon={<CanvasGlyph name="minus" size={14} />}
            onClick={() => setZoom(zoomStep(zoom, -1))}
          />
          <button
            type="button"
            className="pc-seg__btn rai-mono"
            aria-label="Actual size"
            aria-pressed={zoom === 1}
            onClick={() => setZoom(1)}
          >
            {zoom === "fit" ? "100%" : `${Math.round(zoom * 100)}%`}
          </button>
          <Button
            size="sm"
            variant="ghost"
            iconOnly
            aria-label="Zoom in"
            icon={<CanvasGlyph name="plus" size={14} />}
            onClick={() => setZoom(zoomStep(zoom, 1))}
          />
          <button
            type="button"
            className="pc-seg__btn"
            aria-pressed={zoom === "fit"}
            onClick={() => setZoom("fit")}
          >
            Fit
          </button>
        </fieldset>
        <span className="pc-grow" />
        <fieldset className="pc-seg">
          <legend className="sr-only">Background</legend>
          {SURFACES.map((s) => (
            <button
              key={s.id}
              type="button"
              aria-pressed={surface === s.id}
              aria-label={s.label}
              title={s.label}
              className={cx("pc-swatch", `pc-swatch--${s.id}`)}
              onClick={() => setSurface(s.id)}
            />
          ))}
        </fieldset>
        <span className="pc-muted rai-mono">
          {Math.round(natural.width)}×{Math.round(natural.height)}
        </span>
        <Button
          size="sm"
          variant="ghost"
          disabled={!valid}
          icon={<CanvasGlyph name="download" size={13} />}
          onClick={() => downloadText(`${fileBase(title)}.svg`, svg, "image/svg+xml")}
        >
          SVG
        </Button>
        <Button
          size="sm"
          variant="ghost"
          disabled={!valid}
          icon={<CanvasGlyph name="image" size={13} />}
          title={pngFailed ? "This SVG can't be rasterised; download the SVG instead." : undefined}
          onClick={() =>
            void svgToPngBlob(svg).then(
              (png) => downloadBlob(`${fileBase(title)}.png`, png),
              () => setPngFailed(true),
            )
          }
        >
          {pngFailed ? "PNG unavailable" : "PNG"}
        </Button>
      </div>
      <div className={cx("pc-svg__stage", `pc-surface--${surface}`)}>
        <div
          className="pc-svg__device"
          style={width !== null ? { width: `${width}px` } : undefined}
        >
          {valid ? (
            <img
              className={cx("pc-svg__img", zoom === "fit" && "pc-svg__img--fit")}
              src={svgDataUrl(svg)}
              alt={title}
              style={style}
              draggable={false}
            />
          ) : (
            <p className="pc-empty">This isn't a valid SVG document yet.</p>
          )}
        </div>
      </div>
    </div>
  );
}
