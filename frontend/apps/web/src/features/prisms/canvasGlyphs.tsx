import type { PrismKind } from "@rantai/api-client";
import type { SVGProps } from "react";

/* Canvas glyphs the shared Icon set lacks, on the same 24px grid and 1.75 stroke. */
const PATHS = {
  monitor: ["M3 4h18v12H3z", "M8 20h8", "M12 16v4"],
  tablet: ["M6 3h12v18H6z", "M11 18h2"],
  phone: ["M8 3h8v18H8z", "M11.5 18h1"],
  play: ["M7 4v16l13-8z"],
  expand: ["M4 9V4h5", "M20 9V4h-5", "M4 15v5h5", "M20 15v5h-5"],
  minus: ["M5 12h14"],
  plus: ["M12 5v14", "M5 12h14"],
  code: ["m8 7-5 5 5 5", "m16 7 5 5-5 5"],
  terminal: ["M4 5h16v14H4z", "m8 10 3 2-3 2", "M13 15h3"],
  slides: ["M3 5h18v12H3z", "M8 21h8", "M12 17v4"],
  image: ["M4 5h16v14H4z", "m4 16 5-5 4 4 2-2 5 5", "M15.5 9.5h.01"],
  flow: ["M4 4h6v6H4z", "M14 14h6v6h-6z", "M7 10v4a3 3 0 0 0 3 3h4"],
  doc: ["M6 3h9l4 4v14H6z", "M14 3v5h5", "M9 13h6", "M9 17h6"],
  notes: ["M5 4h14v16H5z", "M9 9h6", "M9 13h6", "M9 17h3"],
  printer: ["M7 9V3h10v6", "M5 9h14v8H5z", "M7 14h10v7H7z"],
  share: ["M4 12v7h16v-7", "M12 3v12", "m7 8 5-5 5 5"],
  download: ["M12 4v11", "m7 10 5 5 5-5", "M5 20h14"],
  "chevron-up": ["m18 15-6-6-6 6"],
  comment: [
    "M21 11.5a8.38 8.38 0 0 1-.9 3.8 8.5 8.5 0 0 1-7.6 4.7 8.38 8.38 0 0 1-3.8-.9L3 21l1.9-5.7a8.38 8.38 0 0 1-.9-3.8 8.5 8.5 0 0 1 4.7-7.6 8.38 8.38 0 0 1 3.8-.9h.5a8.48 8.48 0 0 1 8 8v.5z",
  ],
  pin: [
    "M12 21s-6-5.2-6-10a6 6 0 1 1 12 0c0 4.8-6 10-6 10z",
    "M12 11a1.5 1.5 0 1 0 0-3 1.5 1.5 0 0 0 0 3z",
  ],
  pencil: ["M12 20h9", "M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4z"],
  trash: ["M3 6h18", "M8 6V4h8v2", "M19 6l-1 14H6L5 6", "M10 11v6", "M14 11v6"],
  diff: ["M12 5v14", "M5 12h14", "M5 19h14"],
  film: [
    "M4 5h16v14H4z",
    "M8 5v14",
    "M16 5v14",
    "M4 9.5h4",
    "M4 14.5h4",
    "M16 9.5h4",
    "M16 14.5h4",
  ],
  pause: ["M8 5v14", "M16 5v14"],
  "frame-back": ["M6 5v14", "M18 5.5 9 12l9 6.5z"],
  "frame-next": ["M18 5v14", "M6 5.5 15 12l-9 6.5z"],
  "second-back": ["M11.5 6 4 12l7.5 6z", "M20 6l-7.5 6 7.5 6z"],
  "second-next": ["M12.5 6 20 12l-7.5 6z", "M4 6l7.5 6L4 18z"],
  loop: ["m17 2 3 3-3 3", "M4 11V9a4 4 0 0 1 4-4h12", "m7 22-3-3 3-3", "M20 13v2a4 4 0 0 1-4 4H4"],
} as const;

export type CanvasGlyphName = keyof typeof PATHS;

export interface CanvasGlyphProps extends Omit<SVGProps<SVGSVGElement>, "name"> {
  name: CanvasGlyphName;
  size?: number;
}

export function CanvasGlyph({ name, size = 15, className, ...rest }: CanvasGlyphProps) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.75}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
      className={className ? `rai-icon ${className}` : "rai-icon"}
      {...rest}
    >
      {PATHS[name].map((d) => (
        <path key={d} d={d} />
      ))}
    </svg>
  );
}

export const KIND_GLYPHS: Record<PrismKind, CanvasGlyphName> = {
  react: "code",
  html: "monitor",
  svg: "image",
  mermaid: "flow",
  deck: "slides",
  markdown: "doc",
  code: "terminal",
  motion: "film",
};
