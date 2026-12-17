// The engine on the page: compiled once, shared with every player's worker, and loaded here too so
// review geometry (hit-tests, pins, keyboard choices) is answered synchronously by the same build.
// The engine is deterministic (spec §7.4 D7), so this instance and the worker's give equal answers.

import {
  EngineError,
  MotionFilm,
  MotionFonts,
  PACKAGED_FONTS,
  WASM_URL,
  fontAssetPath,
  initEngine,
  engineFingerprint as readEngineFingerprint,
  fontManifestHash as readFontManifestHash,
  toEngineError,
} from "@rantai/motion-engine";
import { useEffect, useSyncExternalStore } from "react";
import { type MotionGeometry, engineGeometry, frameOnlyGeometry } from "./geometry";
import type { MotionScene } from "./scene";
import type { FontBytes } from "./workerProtocol";

/** The engine reads schema 1 and 2; which one a writer may save is the server's decision. */
export const MAX_READ_SCHEMA = 2;

/** The engine's verdict on a body: its scene, or the first defect with its JSON Pointer (§12). */
export type SceneCheck =
  | { ok: true; scene: MotionScene }
  | { ok: false; code: string; path: string };

export type EngineState =
  | { status: "loading" }
  | {
      status: "ready";
      /** The WebAssembly build loaded on this page; playback and geometry must match it. */
      engineFingerprint: string;
      fontManifestHash: string;
      geometryOf: (scene: MotionScene) => MotionGeometry;
      /** The same validator the server runs (`agents-motion`), so the page has no second copy. */
      check: (body: string) => SceneCheck;
    }
  | { status: "failed"; code: string };

export interface EngineAssets {
  module: WebAssembly.Module;
  fonts: FontBytes[];
}

async function compile(): Promise<WebAssembly.Module> {
  const response = await fetch(WASM_URL);
  if (!response.ok) throw new EngineError("engine_unavailable");
  // Streaming needs the server's `application/wasm`; fall back to bytes when it is missing.
  if (typeof WebAssembly.compileStreaming === "function") {
    try {
      return await WebAssembly.compileStreaming(response.clone());
    } catch {
      // Fall through to compiling the bytes.
    }
  }
  return WebAssembly.compile(await response.arrayBuffer());
}

async function fetchFonts(): Promise<FontBytes[]> {
  return Promise.all(
    PACKAGED_FONTS.map(async (font) => {
      const response = await fetch(`/${fontAssetPath(font)}`);
      if (!response.ok) throw new EngineError("font_unavailable");
      return { name: font.file, bytes: new Uint8Array(await response.arrayBuffer()) };
    }),
  );
}

let assets: Promise<EngineAssets> | null = null;

/** The compiled engine and font bytes, fetched once per page; a failure can be retried. */
export function engineAssets(): Promise<EngineAssets> {
  if (!assets) {
    const attempt = Promise.all([compile(), fetchFonts()]).then(([module, fonts]) => ({
      module,
      fonts,
    }));
    assets = attempt;
    attempt.catch(() => {
      if (assets === attempt) assets = null;
    });
  }
  return assets;
}

const CHECKS_KEPT = 64;

/** Geometry and validation for any version, from films loaded on demand by this page's engine. */
export function readyEngine(fonts: MotionFonts): Extract<EngineState, { status: "ready" }> {
  // Versions re-render often and a check lays out every text layer; bodies are immutable per version.
  const checks = new Map<string, SceneCheck>();
  const check = (body: string): SceneCheck => {
    const known = checks.get(body);
    if (known) return known;
    let result: SceneCheck;
    try {
      MotionFilm.load(body, MAX_READ_SCHEMA, fonts).free();
      result = { ok: true, scene: JSON.parse(body) as MotionScene };
    } catch (error) {
      const e = toEngineError(error);
      result = { ok: false, code: e.code, path: e.path };
    }
    checks.set(body, result);
    if (checks.size > CHECKS_KEPT) checks.delete(checks.keys().next().value as string);
    return result;
  };
  return {
    status: "ready",
    engineFingerprint: readEngineFingerprint(),
    fontManifestHash: readFontManifestHash(),
    geometryOf: (scene) =>
      engineGeometry(MotionFilm.load(JSON.stringify(scene), MAX_READ_SCHEMA, fonts), scene),
    check,
  };
}

/**
 * A saved body without the engine, for timing only (shots, fps, length) so whole-frame comments
 * still work. The server ran the same `agents-motion` validator when it saved the version.
 */
export function savedScene(body: string): MotionScene | null {
  try {
    const value: unknown = JSON.parse(body);
    const scene = value as Partial<MotionScene> | null;
    return scene && Array.isArray(scene.scenes) && Number.isSafeInteger(scene.durationFrames)
      ? (scene as MotionScene)
      : null;
  } catch {
    return null;
  }
}

/**
 * The engine's verdict on a body, or null while it loads or when it failed. Callers that must
 * decide now (a chat fence) fall back to the server's verdict on save.
 */
export function checkNow(body: string): SceneCheck | null {
  return state.status === "ready" ? state.check(body) : null;
}

/**
 * Geometry per version for one engine state: null while it loads or for a version that can't
 * play, frame-only when it failed or refused the scene. A new engine state drops the old films.
 */
export function geometryCache() {
  const byVersion = new Map<number, MotionGeometry>();
  let of: EngineState | null = null;
  const forget = () => {
    for (const g of byVersion.values()) g.dispose();
    byVersion.clear();
  };
  return {
    forget,
    get(
      engine: EngineState,
      version: number,
      scene: MotionScene | null,
      allowObjects = true,
    ): MotionGeometry | null {
      if (!scene || engine.status === "loading") return null;
      if (of !== engine) {
        forget();
        of = engine;
      }
      const known = byVersion.get(version);
      if (known) return known;
      let g = frameOnlyGeometry(scene);
      if (engine.status === "ready" && allowObjects) {
        try {
          g = engine.geometryOf(scene);
        } catch {
          // The engine refused this version's scene; whole-frame comments still work.
        }
      }
      byVersion.set(version, g);
      return g;
    },
  };
}

let state: EngineState = { status: "loading" };
let started = false;
const listeners = new Set<() => void>();

function setState(next: EngineState) {
  state = next;
  for (const l of [...listeners]) l();
}

const codeOf = (error: unknown) =>
  error instanceof EngineError ? error.code : "engine_unavailable";

/** Installs an engine that is already loaded (tests run the committed bytes from disk). */
export function provideEngine(next: EngineState): void {
  started = true;
  setState(next);
}

/** Starts loading the page engine; `retry` after a failure starts again. */
export function startEngine(retry = false): void {
  if (started && !retry) return;
  started = true;
  if (typeof WebAssembly === "undefined") {
    setState({ status: "failed", code: "engine_unavailable" });
    return;
  }
  if (state.status !== "loading") setState({ status: "loading" });
  engineAssets()
    .then(async ({ module, fonts }) => {
      await initEngine(module);
      setState(readyEngine(MotionFonts.fromFiles(fonts)));
    })
    .catch((error: unknown) => setState({ status: "failed", code: codeOf(error) }));
}

/** The page engine's state; the first caller starts loading it. */
export function useMotionEngine(): EngineState {
  useEffect(() => startEngine(), []);
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => state,
    () => state,
  );
}
