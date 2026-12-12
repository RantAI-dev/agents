import { type SVGProps, useState } from "react";
import { cx } from "./cx";

export type PixelGlyph =
  | "mascot"
  | "spy"
  | "shield"
  | "browser"
  | "globe"
  | "slides"
  | "workflow"
  | "auto";

export type PixelTileSize = "sm" | "md" | "lg";

interface Layer {
  d: string;
  opacity?: number;
}

/** 11×11 integer-grid glyphs ported from the OSS `agent-pixel-icon.tsx`; ink is currentColor. */
const GLYPHS: Record<PixelGlyph, Layer[]> = {
  shield: [
    { opacity: 0.22, d: "M2 2h7v4H2zM3 6h5v2H3zM4 8h3v1H4zM5 9h1v1H5z" },
    {
      d: "M2 1h7v1H2zM1 2h1v4H1zM9 2h1v4H9zM2 6h1v2H2zM8 6h1v2H8zM3 8h1v1H3zM7 8h1v1H7zM4 9h1v1H4zM6 9h1v1H6zM5 10h1v1H5z",
    },
    { d: "M3 5h1v1H3zM4 6h1v1H4zM5 7h1v1H5zM6 6h1v1H6zM7 5h1v1H7zM8 4h1v1H8z" },
  ],
  browser: [
    { opacity: 0.22, d: "M2 2h7v1H2z" },
    { opacity: 0.45, d: "M3 5h2v4H3z" },
    { opacity: 0.6, d: "M6 8h2v1H6z" },
    {
      d: "M1 1h9v1H1zM1 10h9v1H1zM1 2h1v8H1zM9 2h1v8H9zM2 3h7v1H2zM2 2h1v1H2zM4 2h1v1H4zM6 5h2v2H6z",
    },
  ],
  globe: [
    { opacity: 0.2, d: "M3 2h5v7H3zM2 3h7v5H2z" },
    { opacity: 0.5, d: "M3 3h1v5H3zM7 3h1v5H7z" },
    {
      d: "M3 1h5v1H3zM3 9h5v1H3zM2 2h1v1H2zM8 2h1v1H8zM2 8h1v1H2zM8 8h1v1H8zM1 3h1v5H1zM9 3h1v5H9zM2 5h7v1H2zM5 2h1v7H5z",
    },
  ],
  slides: [
    { opacity: 0.2, d: "M2 2h7v5H2z" },
    {
      d: "M1 1h9v1H1zM1 7h9v1H1zM1 2h1v5H1zM9 2h1v5H9zM3 5h1v1H3zM5 4h1v2H5zM7 3h1v3H7zM5 8h1v1H5zM4 9h1v1H4zM6 9h1v1H6zM3 10h1v1H3zM7 10h1v1H7z",
    },
  ],
  mascot: [
    { opacity: 0.22, d: "M2 3h6v5H2z" },
    {
      d: "M8 1h1v1H8zM2 2h6v1H2zM2 8h6v1H2zM1 3h1v5H1zM8 3h1v5H8zM3 4h1v2H3zM6 4h1v2H6zM9 4h1v3H9zM8 7h1v1H8zM6 9h3v1H6z",
    },
  ],
  /** The mascot in its incognito disguise: fedora with a band, wayfarer shades with a gleam. */
  spy: [
    { opacity: 0.22, d: "M2 3h6v5H2z" },
    { opacity: 0.5, d: "M3 1h5v1H3z" },
    { opacity: 0.4, d: "M2 4h1v1H2zM6 4h1v1H6z" },
    {
      d: "M4 0h3v1H4zM0 2h10v1H0zM1 3h1v5H1zM8 3h1v5H8zM2 8h6v1H2zM9 4h1v3H9zM6 9h3v1H6zM3 4h3v1H3zM7 4h1v1H7zM2 5h2v1H2zM6 5h2v1H6z",
    },
  ],
  workflow: [
    { opacity: 0.28, d: "M2 3h1v1H2zM8 3h1v1H8z" },
    { opacity: 0.6, d: "M4 3h3v1H4zM5 4h1v3H5z" },
    {
      d: "M1 2h3v1H1zM1 4h3v1H1zM1 3h1v1H1zM3 3h1v1H3zM7 2h3v1H7zM7 4h3v1H7zM7 3h1v1H7zM9 3h1v1H9zM4 7h3v3H4z",
    },
  ],
  auto: [
    { opacity: 0.35, d: "M4 4h3v3H4z" },
    { opacity: 0.65, d: "M8 2h1v1H8zM2 8h1v1H2z" },
    { d: "M5 1h1v9H5zM1 5h9v1H1zM4 5h3v1H4zM5 4h1v3H5z" },
  ],
};

export const PIXEL_GLYPHS = Object.keys(GLYPHS) as PixelGlyph[];

export interface PixelIconProps extends Omit<SVGProps<SVGSVGElement>, "children"> {
  glyph: PixelGlyph;
  /** Pixel size of the square; omit to size it with CSS. */
  size?: number;
}

export function PixelIcon({ glyph, size, className, ...rest }: PixelIconProps) {
  return (
    <svg
      viewBox="0 0 11 11"
      width={size}
      height={size}
      fill="currentColor"
      shapeRendering="crispEdges"
      aria-hidden="true"
      focusable="false"
      className={cx("rai-px-ico", className)}
      {...rest}
    >
      {GLYPHS[glyph].map((layer) => (
        <path key={layer.d} d={layer.d} opacity={layer.opacity} />
      ))}
    </svg>
  );
}

export interface PixelAgentTileProps {
  glyph?: PixelGlyph;
  size?: PixelTileSize;
  /** `agent` is the dotted brand-blue badge; `neutral` is the muted tool tile. */
  variant?: "agent" | "neutral";
  /** An uploaded photo; the glyph stands in when there is none or it fails to load. */
  src?: string | null | undefined;
  className?: string;
}

export function PixelAgentTile({
  glyph = "mascot",
  size = "md",
  variant = "agent",
  src,
  className,
}: PixelAgentTileProps) {
  const [failed, setFailed] = useState<string | null>(null);
  if (src && src !== failed) {
    return (
      <img
        className={cx("rai-tile", `rai-tile--${size}`, "rai-tile--photo", className)}
        src={src}
        alt=""
        onError={() => setFailed(src)}
      />
    );
  }
  return (
    <span
      className={cx(
        "rai-tile",
        `rai-tile--${size}`,
        variant === "agent" ? "rai-tile--agent" : "rai-tile--neutral",
        className,
      )}
      aria-hidden="true"
    >
      <PixelIcon glyph={glyph} />
    </span>
  );
}
