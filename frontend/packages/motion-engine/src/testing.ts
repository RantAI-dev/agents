// Bun and Node only: instantiates the committed engine and the packaged fonts from disk, so tests
// and benches run the exact bytes the web build ships, with no network.

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { type FontFile, MotionFonts, PACKAGED_FONTS, WASM_URL, initEngineSync } from "./index";

const FONTS_DIR = new URL("../../../../backend/crates/agents-motion/fonts/", import.meta.url);
const FIXTURES_DIR = new URL("../../../../tests/fixtures/", import.meta.url);

export const wasmBytes = (): Uint8Array => readFileSync(fileURLToPath(WASM_URL));

export function packagedFontFiles(): FontFile[] {
  return PACKAGED_FONTS.map((f) => ({
    name: f.file,
    bytes: new Uint8Array(readFileSync(fileURLToPath(new URL(f.file, FONTS_DIR)))),
  }));
}

let fonts: MotionFonts | null = null;

/** The engine, instantiated once per test process, and the verified packaged fonts. */
export function diskEngine(): { fonts: MotionFonts } {
  if (!fonts) {
    initEngineSync(wasmBytes());
    fonts = MotionFonts.fromFiles(packagedFontFiles());
  }
  return { fonts };
}

/** A shared fixture from `tests/fixtures`, parsed. */
export function fixture<T = unknown>(name: string): T {
  return JSON.parse(readFileSync(fileURLToPath(new URL(name, FIXTURES_DIR)), "utf8")) as T;
}

/** A repository file relative to the root, as text (goldens, engine sources). */
export function repoText(path: string): string {
  return readFileSync(fileURLToPath(new URL(`../../../../${path}`, import.meta.url)), "utf8");
}
