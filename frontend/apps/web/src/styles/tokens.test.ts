import { describe, expect, test } from "bun:test";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { buildThemeCss } from "@rantai/ui";

const UI_SRC = join(import.meta.dir, "../../../../packages/ui/src");
const WEB_SRC = join(import.meta.dir, "..");

function sources(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true, recursive: true })
    .filter((e) => e.isFile() && /\.(css|tsx?)$/.test(e.name) && !e.name.includes(".test."))
    .map((e) => join(e.parentPath, e.name));
}

describe("design tokens", () => {
  // An undefined var() silently computes to nothing: `--rai-bg-elev` left modals with no surface.
  test("every var(--rai-*) used in ui and web sources is defined", () => {
    const text = [UI_SRC, WEB_SRC]
      .flatMap(sources)
      .map((f) => readFileSync(f, "utf8"))
      .join("\n");
    const defined = new Set(
      [...`${buildThemeCss()}\n${text}`.matchAll(/(--rai-[a-z0-9-]+)\s*:/g)].map((m) => m[1]),
    );
    const used = new Set([...text.matchAll(/var\((--rai-[a-z0-9-]+)/g)].map((m) => m[1]));
    expect([...used].filter((name) => !defined.has(name))).toEqual([]);
  });
});
