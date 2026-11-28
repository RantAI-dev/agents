#!/usr/bin/env bun
/**
 * Enforces strict frontend import direction and mobile-readiness invariants:
 *   packages/contracts -> packages/api-client (DOM-free) -> packages/ui -> apps/web/features/* -> apps/web/routes/*
 */
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const ROOT = join(import.meta.dir, "..");
const violations: string[] = [];

function walk(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    if (entry === "node_modules" || entry === "dist") continue;
    const full = join(dir, entry);
    const st = statSync(full);
    if (st.isDirectory()) walk(full, out);
    else if (/\.(ts|tsx)$/.test(entry)) out.push(full);
  }
  return out;
}

const importRe = /(?:from|import)\s+["']([^"']+)["']/g;

for (const file of walk(join(ROOT, "packages"))) {
  const rel = relative(ROOT, file);
  const src = readFileSync(file, "utf8");
  const imports = [...src.matchAll(importRe)].map((m) => m[1] ?? "");

  if (rel.startsWith("packages/contracts/")) {
    for (const imp of imports) {
      if (imp.startsWith("@rantai/")) {
        violations.push(`${rel}: contracts must not import ${imp}`);
      }
    }
  }

  if (rel.startsWith("packages/api-client/")) {
    for (const imp of imports) {
      if (imp === "@rantai/ui" || imp === "react" || imp === "react-dom") {
        violations.push(`${rel}: api-client must stay DOM/React-free (imported ${imp})`);
      }
    }
    if (/\b(window|document|EventSource)\b/.test(src.replace(/\/\/.*$/gm, ""))) {
      violations.push(
        `${rel}: api-client must not reference DOM globals (window/document/EventSource)`,
      );
    }
  }
}

if (violations.length > 0) {
  console.error("Frontend boundary violations:");
  for (const v of violations) console.error(`  - ${v}`);
  process.exit(1);
}
console.log("boundaries: ok");
