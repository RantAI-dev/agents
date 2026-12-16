// The packaged faces of spec §7.3. `fonts.json` in the engine crate is the single source: the web
// build serves each file at `assets/motion-fonts/<sha256>.ttf`, so a changed file is a new URL.

import manifest from "../../../../backend/crates/agents-motion/fonts/fonts.json";

export interface PackagedFont {
  token: string;
  file: string;
  sha256: string;
}

export const PACKAGED_FONTS: readonly PackagedFont[] = manifest.faces.map((f) => ({
  token: f.token,
  file: f.file,
  sha256: f.sha256,
}));

/** Relative to the app's base URL; immutable, because the name is the content hash. */
export const fontAssetPath = (font: PackagedFont): string =>
  `assets/motion-fonts/${font.sha256}.ttf`;
