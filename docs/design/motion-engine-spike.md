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

## Render image and the render CI job (E07 / M11 / M12)

`infra/motion/Dockerfile.render` builds the hardened image of §7.6 and
`scripts/motion-render-ci.sh` is the `render` job in `.github/workflows/ci.yml`. The script
builds the image, pushes it to a throwaway registry on `127.0.0.1` to get a manifest digest,
and runs `agents-eval --suite motion-render` with `MOTION_RENDER_IMAGE=<repo>@sha256:…`. In
that mode the suite starts every child with the worker's own `docker run` arguments
(`agents_sandbox::motion_boundary`, shared with `agents-worker`), a failed self-test is a
failure (no `MOTION_RENDER_SKIP_SELFTEST` fallback), and E07 runs: the same boundary with
`--network=bridge`, then with `/in` mounted `rw` and writable by uid 65534, must each exit `3`
with `sandbox_unavailable` before writing anything. The hardened control is the Sola render.
Without `MOTION_RENDER_IMAGE` the suite keeps the host-binary development mode and reports
E07 as not run.

```sh
scripts/motion-render-ci.sh                       # build, pin, run; non-zero on any failed check
docker buildx build -f infra/motion/Dockerfile.render backend   # the image alone
```

Pins (bumping any of them is a new render build and needs a new digest):

| Part | Pin |
|---|---|
| Build stage | `mirror.gcr.io/library/rust:1.100.0-slim-trixie@sha256:24516ae4487ab804e3db145c93f7240e58e225587ab9b7c62ea31a218727bf67` |
| Runtime base | `gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd` (glibc, no shell) |
| `ffmpeg` / `ffprobe` | FFmpeg 9.1, `mirror.gcr.io/mwader/static-ffmpeg:9.1-1@sha256:52d9dd0ea1d6521e6205634f27bb187860b1c5a4bb8f7f1279aded27184ae138` (static-pie, GPL v3, libx264) |
| Local registry (CI only) | `mirror.gcr.io/library/registry:3@sha256:41d26afe8fcc6a4207477775043700b6a3af939268b9d5b44b8af9bd6aeef2c0` |

- `ffmpeg` is copied from a static build addressed by image digest, rather than a Debian
  package: the digest checks the bytes like a URL plus SHA-256 would, it comes through the
  same mirror as the other bases, and a static binary needs none of the shared libraries
  Debian's `ffmpeg` pulls in, so the runtime stays distroless. The build is GPL with libx264,
  which suits the hosted service only (Appendix B item 4); an image shipped to customers needs
  an LGPL build with libopenh264.
- The fonts are compiled into the child (`Fonts::packaged`, hashes in `fonts.json`); the image
  carries `fonts.json` and the OFL notices under `/usr/share/doc/agents-motion/fonts`.
- The image label `dev.rantai.motion.engine-fingerprint` records `ENGINE_FINGERPRINT`. The job
  prints the digest; publishing each digest to a registry under its fingerprint (release step 3)
  is not automated yet.

Measured 2026-12-17 on an 8-CPU Intel Xeon E5-2680 v4, Linux 6.8, Docker 29.8.2, container
limits `--cpus=4 --memory=6144m`, image
`sha256:0ff7b0cad2c5a43b267e328b5030875c57033d59ef927b2e6255b53c687e5dfd` (476.9 MB
unpacked), one warm run (image local, no queue):

| Check | Result |
|---|---|
| M12 `delivery1080`, silent | 360 frames 1920×1080, verified, min PSNR 43.81 dB, first/last 44.36 / 44.49 dB; child wall 550.8 s (render 539.4 s, encode 1.0 s, verify 9.7 s); child peak RSS 2,978,588 KiB (2.84 GiB) |
| M12 `proof720`, 12 s audio bed | 360 frames 1280×720, verified, min PSNR 42.59 dB, audio offset 0 samples (576,000 decoded); child wall 245.6 s; peak RSS 1,332,736 KiB |
| E07 | network reachable: exit 3 `sandbox_unavailable`; writable `/in`: exit 3 `sandbox_unavailable`; hardened runs: self-test exit 0 and both films rendered |
| M11 negatives | bad job profile `invalid_request`, oversized scene `motion_invalid`, corrupt still and missing still `asset_unavailable` |
| Whole suite | 900 s; whole script 15:58 including the eval build |

The 12-second 1080p export misses the §9 budget (warm p95 ≤ 90 s) by about 6×: the child
used about 1.1 CPUs, so frame rendering is effectively single-threaded and the other three
cores sit idle. Peak RSS is within the 6 GiB budget. This is one run, not the p95 of 20.

Proof that E07 can fail: with the self-test bypassed inside the weakened container
(`MOTION_RENDER_SKIP_SELFTEST=1` added to the network-reachable run), the suite failed with
`E07 network-reachable: expected exit 3 sandbox_unavailable, got exit 0`.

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
  browser accessibility (M13) and aarch64 cross-target parity are outside this backend
  milestone-0 work. The audio-bed M12 run and the hardened-image E07 run are in the render
  image section above.

## Audit remediation notes (2026-12-17)

**Audio alignment rule (F18, §7.9).** Correlate the decoded MP4 audio against an informative
48,000-sample reference window starting at the first non-silent reference sample (within ±2,400
samples, one frame = 1,600 samples). A silent or all-zero reference yields no informative window,
so correlation is treated as ambiguous: accept lag 0 only when the encoded and reference audio
stream timestamps agree; a non-silent reference whose best correlation is not positive fails
verification. The render child and `agents-eval` motion-render verification apply the same rule.

**F14 peak memory (local host, dev-profile `agents-motion-render` at opt-level 3, 4 threads,
pinned FFmpeg 7.0.2 static).** Inputs: 1,800 frames, one 1920×1080 scene with four 4000×4000
solid-colour high-compression PNG stills (64 MP aggregate decoded stills, the validator cap).

| Profile | Render target | Frames | Child report peak RSS | `/usr/bin/time -v` max RSS | Wall |
|---|---|---:|---:|---:|---:|
| `proof720` | 1280×720 | 1,800 | 421,876 KiB (412 MiB) | 421,876 KiB | 8.57 s |
| `delivery1080` | 1920×1080 | 1,800 | 637,344 KiB (622 MiB) | 686,068 KiB (670 MiB) | 21.27 s |

Both stay well below the 6 GiB worker limit; the verification decode now streams into one reused
frame buffer and checks exact EOF/exit status instead of collecting raw RGBA stdout.
