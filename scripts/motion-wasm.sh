#!/usr/bin/env bash
# Build agents-motion for wasm32 and write the browser bindings into the web package.
# The output is committed: CI has no wasm toolchain, and src/build.test.ts in the package fails when
# it no longer matches ENGINE_FINGERPRINT or the font manifest. Rerun after any engine change.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
out="frontend/packages/motion-engine/dist"
want="$(sed -n 's/^wasm-bindgen = "\(.*\)"$/\1/p' backend/crates/agents-motion-wasm/Cargo.toml)"
have="$(wasm-bindgen --version | awk '{print $2}')"
if [ "$want" != "$have" ]; then
  echo "motion-wasm: wasm-bindgen CLI $have does not match the crate's $want" >&2
  echo "  cargo install wasm-bindgen-cli --version $want --locked" >&2
  exit 1
fi
(cd backend && cargo build --release --target wasm32-unknown-unknown -p agents-motion-wasm)
rm -rf "$out"
mkdir -p "$out"
wasm-bindgen --target web --out-dir "$out" --out-name motion_engine \
  backend/target/wasm32-unknown-unknown/release/agents_motion_wasm.wasm
printf 'motion-engine wasm written to %s (%s bytes)\n' "$out" "$(wc -c < "$out/motion_engine_bg.wasm")"
