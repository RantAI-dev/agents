#!/usr/bin/env bash
# Motion engine browser benches: E05 (canvas fast path within T3 on all 360 Sola frames) and E09
# (live-playback timings), headless in Chromium, Firefox and WebKit.
#
# Uses the Playwright image agents-sandbox already runs when Docker is available; otherwise a local
# Playwright install (PLAYWRIGHT_MODULE=/path/to/node_modules/playwright, or one on the resolve
# path). Options: MOTION_BENCH_RUNS=parity,playback  MOTION_BENCH_BROWSERS=chromium,firefox,webkit
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
runner="frontend/apps/web/src/features/prisms/motion/bench/run.ts"
image="${RANTAI_SANDBOX_PLAYWRIGHT_IMAGE:-mcr.microsoft.com/playwright:v1.56.1-noble}"
version="${image##*:v}"
version="${version%%-*}"

if [ -z "${PLAYWRIGHT_MODULE:-}" ] && command -v docker >/dev/null && docker image inspect "$image" >/dev/null 2>&1; then
  # The image carries the browsers; the matching Playwright package and Bun are added per run.
  exec docker run --rm --ipc=host -v "$PWD:/repo" -w /repo \
    -e MOTION_BENCH_RUNS -e MOTION_BENCH_BROWSERS -e MOTION_BENCH_TIMEOUT_MS \
    "$image" bash -euc "
      npm i -g --silent bun playwright@$version >/dev/null
      cd frontend && bun install --frozen-lockfile >/dev/null && cd ..
      PLAYWRIGHT_MODULE=\"\$(npm root -g)/playwright/index.js\" bun $runner"
fi

if [ -z "${PLAYWRIGHT_MODULE:-}" ]; then
  PLAYWRIGHT_MODULE="$(node -p 'require.resolve("playwright")' 2>/dev/null || true)"
fi
if [ -z "$PLAYWRIGHT_MODULE" ]; then
  echo "motion-bench: no Docker image $image and no local Playwright; set PLAYWRIGHT_MODULE" >&2
  exit 2
fi
PLAYWRIGHT_MODULE="$PLAYWRIGHT_MODULE" exec bun "$runner"
