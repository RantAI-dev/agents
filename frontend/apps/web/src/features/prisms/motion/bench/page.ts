// The bench page `scripts/motion-bench.sh` opens in each browser: `?run=parity` (E05) or
// `?run=playback` (E09). The result lands on `window.__bench` for the runner to collect.

import {
  MotionFilm,
  MotionFonts,
  PACKAGED_FONTS,
  engineFingerprint,
  fontAssetPath,
  initEngine,
} from "@rantai/motion-engine";
import { type WorkerLike, createEngineClient } from "../engineClient";
import { canvasFiltersWork } from "../fastPath";
import type { FontBytes } from "../workerProtocol";
import { fastPathParity } from "./fastPathParity";
import { HEIGHT, WIDTH, measure } from "./playbackBench";

async function bytes(url: string): Promise<Uint8Array> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: ${response.status}`);
  return new Uint8Array(await response.arrayBuffer());
}

async function run(kind: string | null): Promise<unknown> {
  const module = await WebAssembly.compile(
    (await bytes("/engine.wasm")) as Uint8Array<ArrayBuffer>,
  );
  const fonts: FontBytes[] = await Promise.all(
    PACKAGED_FONTS.map(async (f) => ({ name: f.file, bytes: await bytes(`/${fontAssetPath(f)}`) })),
  );
  const sola = new TextDecoder().decode(await bytes("/sola.json"));
  await initEngine(module);
  const env = { userAgent: navigator.userAgent, engine: engineFingerprint(), simd128: false };

  if (kind === "parity") {
    const film = MotionFilm.load(sola, 2, MotionFonts.fromFiles(fonts));
    const report = fastPathParity(film, (JSON.parse(sola) as { width: number }).width);
    film.free();
    // Where filters don't render, the player never uses the fast path, so T3 does not apply.
    return { env, parity: report, fastPathAvailable: canvasFiltersWork() };
  }

  if (kind === "playback") {
    const canvas = document.createElement("canvas");
    canvas.width = WIDTH;
    canvas.height = HEIGHT;
    document.body.append(canvas);
    const worker = new Worker("/engineWorker.js", { type: "module", name: "motion-engine" });
    const client = createEngineClient(worker as unknown as WorkerLike);
    client.init(Promise.resolve({ module, fonts }), canvas.transferControlToOffscreen());
    const engine = await measure(client, sola, "exact");
    const live = await measure(client, sola, "live");
    client.dispose();
    return { env, playback: [engine, live] };
  }
  throw new Error(`unknown run ${kind}`);
}

const out = window as unknown as { __bench?: { ok: boolean; result?: unknown; error?: string } };
run(new URLSearchParams(location.search).get("run")).then(
  (result) => {
    out.__bench = { ok: true, result };
  },
  (error: unknown) => {
    out.__bench = { ok: false, error: error instanceof Error ? error.message : String(error) };
  },
);
