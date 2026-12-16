#!/usr/bin/env bash
# Build agents-motion for wasm32 and generate the browser bindings into the web package dist.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
out="frontend/packages/motion-engine/dist"
mkdir -p "$out"
(cd backend && cargo build --release --target wasm32-unknown-unknown -p agents-motion-wasm)
wasm-bindgen --target web --out-dir "$out" --out-name motion_engine \
  backend/target/wasm32-unknown-unknown/release/agents_motion_wasm.wasm
printf 'motion-engine wasm written to %s\n' "$out"
