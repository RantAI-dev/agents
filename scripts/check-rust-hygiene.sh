#!/usr/bin/env bash
# Mechanical Rust architecture & anti-debt hygiene gate (blueprint §3).
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# 1. Forbid serde_json/preserve_order workspace-wide
if (cd backend && cargo tree -e features -i serde_json 2>/dev/null | grep -q 'preserve_order'); then
  echo "rust-hygiene: FAIL — serde_json/preserve_order is enabled; use RFC 8785 JCS canonicalization instead." >&2
  exit 1
fi

# 2. Crate dependency graph invariants via cargo metadata
(cd backend && cargo metadata --no-deps --format-version 1) | python3 -c '
import json, sys

meta = json.load(sys.stdin)
pkgs = {p["name"]: [d["name"] for d in p["dependencies"] if d.get("kind") is None] for p in meta["packages"]}

errors = []
telemetry_allowed = {"agents-server", "agents-worker"}
for name, deps in pkgs.items():
    if "agents-telemetry" in deps and name not in telemetry_allowed:
        errors.append(f"{name} depends on agents-telemetry (allowed only in {sorted(telemetry_allowed)})")
    if name == "agents-server" and "agents-eval" in deps:
        errors.append("agents-server must never depend on agents-eval")
    if name != "agents-server" and "agents-server" in deps:
        errors.append(f"{name} must not depend on agents-server")

if errors:
    for e in errors:
        print(f"rust-hygiene: FAIL — {e}", file=sys.stderr)
    sys.exit(1)
'

# 3. Every #[instrument(...)] attribute must specify skip_all
bad_inst="$(grep -rn '#\[instrument' backend/crates/ | grep -v 'skip_all' || true)"
if [ -n "$bad_inst" ]; then
  echo "rust-hygiene: FAIL — #[instrument] without skip_all found:" >&2
  echo "$bad_inst" >&2
  exit 1
fi

# 4. Zero legacy v1 parity markers in backend/
bad_legacy="$(grep -rnE '\b(NextAuth|Prisma|differences\.md)\b' backend/crates/ || true)"
if [ -n "$bad_legacy" ]; then
  echo "rust-hygiene: FAIL — legacy v1 marker found in backend/:" >&2
  echo "$bad_legacy" >&2
  exit 1
fi

echo "rust-hygiene: ok"
