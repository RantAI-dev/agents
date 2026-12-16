# Motion engine spike (milestone 0)

Date: 2026-12-16. Spec: [prism-motion.md](../specs/prism-motion.md) revision 2.
Engine fingerprint: `motion-engine/1`.

## Machine and toolchain

- Linux 7.0.0-48-generic x86_64, 24 logical CPUs, AMD Ryzen AI 9 HX 470.
- `rustc 1.100.1 (20ddd0171 2026-11-25)`, `node v26.14.0`.
- Static FFmpeg `N-130073-g2a475454f8` (GPL build) and matching `ffprobe` were downloaded
  to `/tmp/motion-ffmpeg` for these measurements; no binaries are committed or used by
  `cargo` tests.

## Decisions

### Fonts (§7.3)

- `fonts/Geist.ttf` and `fonts/GeistMono.ttf` are decompressed to TrueType from the
  repository's shipped `Geist-Variable.woff2` and `GeistMono-Variable.woff2` (upstream
  v1.200), with the existing Geist `OFL.txt`.
- `fonts/SourceSerif4.ttf` is the Source Serif 4 variable font
  (`wght 200–900`, `opsz 8–60`, SIL OFL 1.1), with `OFL-SourceSerif4.txt` beside it.
- `fonts/fonts.json` pins every file's SHA-256 and axis range; `Fonts::from_files`
  rejects any mismatch with `font_unavailable`. Manifest hash:
  `67fdc925bbe2c14a57081ca885007f3dab92dce1887d303fc0b996615a961301`.
- `cosmic-text` 0.19 + `swash` shape and outline the variable faces using their `wght`
  axis directly; no static-weight fallback instances were needed. Schema-1 weights clamp
  to [100, 900] and round to the nearest 100; schema-2 validates the nine weights.
- Unhinted outlines are filled by `tiny-skia`; all three faces are bundled in the crate
  for native builds and supplied through `MotionFonts.fromFiles` for WebAssembly.

### `simd` (D5)

- `tiny-skia` is built with `default-features = false, features = ["std", "png-format"]`;
  the `simd` feature stays **off**. With it off, all 360 Sola draw lists and 1280×720
  rasters are byte-identical between native x86_64 and WebAssembly (`wasm32-unknown-unknown`).
- `aarch64-unknown-linux-gnu` was not available on this machine, so SIMD-on parity across
  all three targets was not proven; `simd` therefore remains disabled.

### `unsafe_code` (D10)

- `agents-motion` inherits the workspace `unsafe_code = "forbid"` and compiles cleanly with
  no unsafe blocks.
- The wasm-bindgen macro generates unsafe glue, so only the thin `agents-motion-wasm`
  crate sets `#![allow(unsafe_code, reason = "wasm-bindgen expands generated unsafe glue in this crate only")]`
  on its first line. This is the only exception; Appendix B item 3.

## Golden fingerprint (E03)

`backend/crates/agents-motion/tests/golden/manifest.json`:

```json
{
  "cosmicText": "0.19.0",
  "engineFingerprint": "motion-engine/1",
  "fontManifestHash": "67fdc925bbe2c14a57081ca885007f3dab92dce1887d303fc0b996615a961301",
  "tinySkia": "0.12.0"
}
```

The golden folder contains `sola-frames.tsv` (360 rows: frame, draw-list SHA-256,
1280×720 raster SHA-256), 18 Sola PNGs (`sola-f000.png` … `sola-f359.png`), the 139
valid schema-2 fixture PNGs at 960×540, and `manifest.json`. `UPDATE_GOLDEN=1` refuses
to rewrite goldens while the fingerprint is unchanged.

## Native vs WebAssembly parity (E04)

Node v26 loaded `frontend/packages/motion-engine/dist/motion_engine.js` +
`motion_engine_bg.wasm` with the three packaged faces, loaded `motion-sola.json` at
schema 2, and compared every frame 0–359 against `tests/golden/sola-frames.tsv`:

- 360/360 draw-list SHA-256 hashes equal native (bit-identical canonical `MDL` encoding).
- 360/360 1280×720 RGBA raster SHA-256 hashes equal native (no tolerance; 0 mismatches).
- The WebAssembly run took ~162 s for all 360 frames in Node on this machine.
- `scripts/motion-wasm.sh` rebuilds the bindings into `frontend/packages/motion-engine/dist/`.

## Render timings (360 Sola frames, this machine)

Measured with the release-profile `agents-motion-render` child and static FFmpeg. GNU
`time -v` gives process CPU and peak RSS; the child's own `report.json` gives stage wall
times.

| Profile / raster | Wall (child) | CPU user + sys | Peak RSS | Child render | Child verify | Min PSNR | MP4 bytes |
|---|---:|---:|---:|---:|---:|---:|---:|
| `delivery1080` 1920×1080 | 213.4 s | 259.09 + 14.11 s = 273.20 s | 2,982,292 KiB (~2.84 GiB) | 210,936 ms | 2,448 ms | 43.81 dB | 3,592,815 |
| `proof720` 1280×720 | 95.9 s | 95.98 + 5.61 s = 101.59 s | 1,332,572 KiB (~1.27 GiB) | 94,409 ms | 1,474 ms | 42.59 dB | 1,101,190 |

For `delivery1080`, the `motion-render` suite wrapped `cargo run -p agents-eval --
--suite motion-render` in `/usr/bin/time -v`: overall wall 3:55.93 (235.9 s), user
259.09 s, sys 14.11 s, maximum RSS 2,980,968 KiB; its independent verification pass took
18,847 ms and decoded all 2,985,984,000 raw RGBA bytes. For `proof720`, `/usr/bin/time -v`
ran the child directly: wall 1:35.94 (95.9 s), user 95.98 s, sys 5.61 s, maximum RSS
1,330,092 KiB.

## MP4 verification output (E07 / M12)

Command: `MOTION_RENDER_FFMPEG=…/ffmpeg MOTION_RENDER_FFPROBE=…/ffprobe
AGENTS_MOTION_RENDER_BIN=backend/target/debug/agents-motion-render cargo run -p agents-eval
-- --suite motion-render`.

- **Isolation self-test:** on this network-reachable workstation the child's default
  self-test correctly exited `3` (`sandbox_unavailable`), demonstrating the E07 fail-closed
  path. A hardened-container run was not available here; the suite then re-ran the child
  locally with `MOTION_RENDER_SKIP_SELFTEST=1` (test-only override; the supervisor never
  sets it) to exercise rendering/verification. The suite records `isolationSelfTestExit: 3`.
- **Encoder configuration:** `MOTION_ENCODER` selects `libx264` (hosted default) or `libopenh264` (shipped images, Appendix B item 4) with the same §7.8 argument templates; no request field reaches the encoder flag.
- **Output:** `delivery1080` H.264 MP4, 1920×1080, `yuv420p`, 360 frames, no audio stream,
  3,592,815 bytes (3.43 MiB); FFmpeg decoded raw video byte count exactly
  `360 × 1920 × 1080 × 4 = 2,985,984,000`, and every frame met the ≥38 dB quarter-luma
  PSNR check (minimum 43.81 dB; full-child per-frame check includes blank-frame variance
  rejection).
- **Independent suite checks:** ffprobe confirmed h264/yuv420p/1920×1080 and no audio
  stream; the suite decoded all 360 frames and compared first/last frames to fresh engine
  renders: first PSNR 44.36 dB, last PSNR 44.49 dB, both non-blank.
- **Child report:** `verified: true`, `frameCount: 360`, `width: 1920`, `height: 1080`,
  `minPsnr: 43.8076`, `timingsMs.render: 210936`, `timingsMs.verify: 2448`,
  `timingsMs.total: 213396`, `peakRssKiB: 2982292`. The report was written to the child's
  `/out` (`report.json`) and merged with suite timings by `agents-eval`.

## Live playback (E09) and the canvas fast path (E05)

Command: `scripts/motion-bench.sh` (`frontend/apps/web/src/features/prisms/motion/bench/`).
It builds the bench page and the real engine worker, serves them with the committed
WebAssembly build, the packaged fonts and `motion-sola.json`, and drives headless Chromium,
Firefox and WebKit through Playwright. Docker was not available on this machine, so the
`mcr.microsoft.com/playwright:v1.56.1-noble` image was not used; a local Playwright 1.65.2 ran
the browsers below. The WebAssembly build has no `simd128` (D5).

Procedure (spec §4): load Sola, render frames 0–29 once, then all 360 frames in order three
times at 1280 × 720. Each time is the engine worker's own, from receiving `render` to
`painted`. `engine` renders every frame with the engine (`exact`); `live` is what the player
does during playback, which turns on the fast path after the engine's p95 over its live frames
passes 25 ms. The WebKit rows are from a rerun after the filter probe described below.

| Browser (headless) | Path | Frames | Mean ms | p50 | p95 | Max | > 33.3 ms | Fast-path frames | Budget |
|---|---|---:|---:|---:|---:|---:|---:|---:|---|
| Chromium 159.0.8154.6 | engine | 1080 | 463.4 | 441.4 | 806.4 | 1123.7 | 100.00% | 0 | miss |
| Chromium 159.0.8154.6 | live | 1080 | 36.4 | 33.3 | 70.4 | 96.3 | 48.24% | 1080 | miss |
| Firefox 159.0 | engine | 1080 | 349.0 | 337.0 | 592.0 | 1491.0 | 100.00% | 0 | miss |
| Firefox 159.0 | live | 1080 | 46.7 | 43.0 | 82.0 | 96.0 | 100.00% | 1080 | miss |
| WebKit 27.2 | engine | 1080 | 432.5 | 405.0 | 821.0 | 1499.0 | 100.00% | 0 | miss |
| WebKit 27.2 | live | 1080 | 410.6 | 402.0 | 715.0 | 876.0 | 100.00% | 0 | miss |

**Decision: the fast path is built.** Engine-only live playback misses the budget
(p95 ≤ 25 ms, ≤ 1% over 33.3 ms) by more than 20× in every browser, so §4's condition for
building it holds. The player enables it per playback session as §4 specifies; paused frames,
seeks, steps, posters and pins stay on the engine.

**Fast-path parity (E05, tier T3, all 360 Sola frames at 1280 × 720):**

| Browser | Frames outside T3 | Worst mean abs diff | Worst share of pixels > 32 apart |
|---|---:|---:|---:|
| Chromium 159.0.8154.6 | 0 | 0.423 / 255 (frame 240) | 0.122% (frame 131) |
| Firefox 159.0 | 0 | 0.219 / 255 (frame 240) | 0.075% (frame 71) |
| WebKit 27.2 | 356 | 0.992 / 255 (frame 253) | 1.571% (frame 253) |

WebKit keeps `ctx.filter` but never applies it, so every blur and drop shadow is missing. The
worker probes this once (`canvasFiltersWork`); where filters do not render, it never uses the
fast path, and live frames stay on the exact engine. That is the WebKit `live` row above.

**Open:** even the fast path misses the live budget here (p95 70 ms in Chromium, 82 ms in
Firefox). These runs were headless on a laptop (Radeon 890M iGPU); whether the headless canvas used
the GPU was not checked, and CPU rasterisation of the blurs would explain the gap. The §9 reference desktop and midrange phone with stable Chrome, Safari and Firefox were not
available, so the measurement that would confirm the budget on real devices is still to run
with the same script.

## Remaining checks / not verified here

- Live playback on the §9 reference devices with GPU canvas (E09 above ran headless here),
  browser accessibility (M13), aarch64 cross-target
  parity, and audio-bed M12 runs are outside this backend milestone-0 work or require the
  partner web package/render image.
