// The committed WebAssembly build must be the engine in this tree. CI has no wasm toolchain, so this
// is the check that someone reran `scripts/motion-wasm.sh` after an engine change: every change that
// can alter a pixel bumps ENGINE_FINGERPRINT (spec §7.1), and the font manifest pins the faces.

import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { engineFingerprint, fontManifestHash } from "./index";
import { diskEngine, repoText } from "./testing";

diskEngine();

describe("the committed engine build", () => {
  test("carries the engine crate's ENGINE_FINGERPRINT", () => {
    const lib = repoText("backend/crates/agents-motion/src/lib.rs");
    const declared = /pub const ENGINE_FINGERPRINT: &str = "([^"]+)";/.exec(lib)?.[1];
    expect(declared).toMatch(/^motion-engine\/\d+$/);
    expect(engineFingerprint()).toBe(declared as string);
  });

  test("carries font_manifest_hash() of the packaged fonts.json", () => {
    const json = repoText("backend/crates/agents-motion/fonts/fonts.json");
    const expected = createHash("sha256").update(json).digest("hex");
    expect(fontManifestHash()).toBe(expected);
  });

  test("matches the golden manifest the native goldens were written under", () => {
    const manifest = JSON.parse(
      repoText("backend/crates/agents-motion/tests/golden/manifest.json"),
    );
    expect(engineFingerprint()).toBe(manifest.engineFingerprint);
    expect(fontManifestHash()).toBe(manifest.fontManifestHash);
  });
});
