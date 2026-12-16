// Runs the motion benches (E05 fast-path parity, E09 live playback) headless in Chromium, Firefox
// and WebKit through Playwright, and prints a Markdown table plus the raw JSON. Started by
// `scripts/motion-bench.sh`, which picks the Playwright module (`PLAYWRIGHT_MODULE`).

import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { PACKAGED_FONTS, fontAssetPath } from "@rantai/motion-engine";
import { fixture, wasmBytes } from "@rantai/motion-engine/testing";
import type { ParityReport } from "./fastPathParity";
import type { PathStats } from "./playbackBench";

interface Browser {
  version(): string;
  newPage(): Promise<{
    goto(url: string): Promise<unknown>;
    waitForFunction(fn: string, arg: null, opts: { timeout: number }): Promise<unknown>;
    evaluate<T>(fn: string): Promise<T>;
  }>;
  close(): Promise<void>;
}
type Launcher = { launch(opts: { headless: boolean }): Promise<Browser> };

const here = (path: string) => new URL(path, import.meta.url).pathname;
const FONTS_DIR = here("../../../../../../../../backend/crates/agents-motion/fonts/");

const runs = (process.env.MOTION_BENCH_RUNS ?? "parity,playback").split(",");
const browsers = (process.env.MOTION_BENCH_BROWSERS ?? "chromium,firefox,webkit").split(",");
const timeout = Number(process.env.MOTION_BENCH_TIMEOUT_MS ?? 30 * 60_000);

const out = mkdtempSync(join(tmpdir(), "motion-bench-"));
const built = await Bun.build({
  entrypoints: [here("./page.ts"), here("../engineWorker.ts")],
  outdir: out,
  target: "browser",
  format: "esm",
  naming: "[name].js",
});
if (!built.success) {
  for (const log of built.logs) console.error(log);
  process.exit(1);
}

const sola = JSON.stringify(fixture<{ scene: unknown }>("motion-sola.json").scene);
const fonts = new Map(PACKAGED_FONTS.map((f) => [`/${fontAssetPath(f)}`, f.file]));
const server = Bun.serve({
  port: 0,
  fetch(req) {
    const path = new URL(req.url).pathname;
    if (path === "/") {
      return new Response(
        '<!doctype html><meta charset="utf-8"><script type="module" src="/page.js"></script>',
        {
          headers: { "content-type": "text/html" },
        },
      );
    }
    if (path === "/page.js" || path === "/engineWorker.js") {
      return new Response(Bun.file(join(out, path.slice(1))), {
        headers: { "content-type": "text/javascript" },
      });
    }
    if (path === "/engine.wasm")
      return new Response(wasmBytes(), { headers: { "content-type": "application/wasm" } });
    if (path === "/sola.json")
      return new Response(sola, { headers: { "content-type": "application/json" } });
    const font = fonts.get(path);
    if (font)
      return new Response(readFileSync(FONTS_DIR + font), {
        headers: { "content-type": "font/ttf" },
      });
    return new Response("not found", { status: 404 });
  },
});

const loaded = (await import(process.env.PLAYWRIGHT_MODULE ?? "playwright")) as {
  default?: unknown;
};
// Playwright is CommonJS: its launchers sit on `default` when imported from an ES module.
const playwright = (loaded.default ?? loaded) as Record<string, Launcher>;
const results: {
  browser: string;
  version: string;
  run: string;
  ok: boolean;
  result?: unknown;
  error?: string;
}[] = [];
for (const name of browsers) {
  let browser: Browser | null = null;
  try {
    browser = await (playwright[name] as Launcher).launch({ headless: true });
    for (const run of runs) {
      const page = await browser.newPage();
      await page.goto(`http://127.0.0.1:${server.port}/?run=${run}`);
      await page.waitForFunction("window.__bench !== undefined", null, { timeout });
      const r = await page.evaluate<{ ok: boolean; result?: unknown; error?: string }>(
        "window.__bench",
      );
      results.push({ browser: name, version: browser.version(), run, ...r });
      console.error(`${name} ${run}: ${r.ok ? "done" : r.error}`);
    }
  } catch (error) {
    results.push({
      browser: name,
      version: "",
      run: "launch",
      ok: false,
      error: String(error).split("\n")[0] ?? "",
    });
    console.error(`${name}: ${String(error).split("\n")[0]}`);
  } finally {
    await browser?.close();
  }
}
server.stop();
rmSync(out, { recursive: true, force: true });

const f1 = (n: number) => n.toFixed(1);
console.log(
  "| Browser | Path | Frames | Mean ms | p50 | p95 | Max | > 33.3 ms | Fast-path frames | Budget |",
);
console.log("|---|---|---:|---:|---:|---:|---:|---:|---:|---|");
for (const r of results.filter((x) => x.run === "playback" && x.ok)) {
  for (const s of (r.result as { playback: PathStats[] }).playback) {
    console.log(
      `| ${r.browser} ${r.version} | ${s.path} | ${s.frames} | ${f1(s.mean)} | ${f1(s.p50)} | ${f1(s.p95)} | ${f1(s.max)} | ${s.slowPct.toFixed(2)}% | ${s.fastFrames} | ${s.pass ? "pass" : "miss"} |`,
    );
  }
}
let parityFailed = false;
for (const r of results.filter((x) => x.run === "parity" && x.ok)) {
  const { parity: p, fastPathAvailable } = r.result as {
    parity: ParityReport;
    fastPathAvailable: boolean;
  };
  // T3 binds only where the player would use the fast path.
  parityFailed ||= fastPathAvailable && p.failures.length > 0;
  console.log(
    `\nE05 ${r.browser} ${r.version}: ${p.frames} frames, ${p.failures.length} outside T3; worst mean ${(p.worstMeanAbs.meanAbs * 255).toFixed(3)}/255 (frame ${p.worstMeanAbs.frame}), worst far-pixel share ${(p.worstFarShare.farShare * 100).toFixed(3)}% (frame ${p.worstFarShare.frame})${fastPathAvailable ? "" : "; canvas filters do not render here, so the player keeps live frames on the engine"}`,
  );
}
console.log(`\n${JSON.stringify(results, null, 2)}`);
process.exit(parityFailed || results.some((r) => !r.ok) ? 1 : 0);
