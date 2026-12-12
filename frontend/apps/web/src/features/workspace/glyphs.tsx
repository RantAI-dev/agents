import type { SVGProps } from "react";

/* Stroke glyphs the shared Icon set lacks, drawn on the same 24px grid and 1.75 stroke. */
const PATHS = {
  pencil: ["M4 20h4L19 9a2.83 2.83 0 0 0-4-4L4 16z", "m13.5 6.5 4 4"],
  trash: [
    "M4 7h16",
    "M10 11v6",
    "M14 11v6",
    "M6 7l1 12a2 2 0 0 0 2 2h6a2 2 0 0 0 2-2l1-12",
    "M9 7V4h6v3",
  ],
  refresh: [
    "M20 11a8 8 0 0 0-14.9-3.9L4 9",
    "M4 4v5h5",
    "M4 13a8 8 0 0 0 14.9 3.9L20 15",
    "M20 20v-5h-5",
  ],
  download: ["M12 4v11", "m7 10 5 5 5-5", "M5 20h14"],
  upload: ["M12 16V4", "m7 9 5-5 5 5", "M5 20h14"],
  "thumb-up": [
    "M7 11v9H4a1 1 0 0 1-1-1v-7a1 1 0 0 1 1-1z",
    "M7 11l4-8a2.5 2.5 0 0 1 2.5 2.5V9H19a2 2 0 0 1 2 2.3l-1.2 7A2 2 0 0 1 17.8 20H7",
  ],
  "thumb-down": [
    "M17 13V4h3a1 1 0 0 1 1 1v7a1 1 0 0 1-1 1z",
    "M17 13l-4 8a2.5 2.5 0 0 1-2.5-2.5V15H5a2 2 0 0 1-2-2.3l1.2-7A2 2 0 0 1 6.2 4H17",
  ],
  "arrow-down": ["M12 5v14", "m19 12-7 7-7-7"],
  paperclip: ["m20 11-8.5 8.5a5 5 0 0 1-7-7L13 4a3.5 3.5 0 0 1 5 5l-8.5 8.5a2 2 0 0 1-3-3L14 7"],
} as const;

export type GlyphName = keyof typeof PATHS;

export interface GlyphProps extends Omit<SVGProps<SVGSVGElement>, "name"> {
  name: GlyphName;
  size?: number;
}

export function Glyph({ name, size = 16, className, ...rest }: GlyphProps) {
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
