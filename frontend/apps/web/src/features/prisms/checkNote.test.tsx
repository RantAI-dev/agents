import { describe, expect, test } from "bun:test";
import type { PrismDto, PrismVersionDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { CheckNote } from "./CheckNote";

const T = "2026-12-14T09:00:00Z";
const prism = (over: Partial<PrismDto> = {}): PrismDto => ({
  id: "p1",
  kind: "svg",
  title: "Logo",
  latestVersion: 2,
  currentVersion: 1,
  createdAt: T,
  ...over,
});
const version = (validationStatus: string): PrismVersionDto => ({
  id: "v2",
  version: 2,
  manifestObjectKey: "",
  contentSha256: "",
  bodyContent: "<svg><g></svg>",
  createdAt: T,
  validationStatus,
  validationDiagnostics: ["unclosed element <g>"],
});

describe("a version that failed its check", () => {
  test("says what is wrong, what others still see, and offers the fix", () => {
    const html = renderToStaticMarkup(
      <CheckNote prism={prism()} version={version("invalid")} onFix={() => undefined} />,
    );
    expect(html).toContain("v2 has errors.");
    expect(html).toContain("The gallery keeps showing v1.");
    expect(html).toContain("unclosed element &lt;g&gt;");
    expect(html).toContain("Fix with AI");
  });

  test("a version without errors says nothing, nor does an app, whose console already does", () => {
    for (const [p, v] of [
      [prism(), version("ok")],
      [prism(), version("unchecked")],
      [prism({ kind: "react" }), version("invalid")],
    ] as const) {
      expect(renderToStaticMarkup(<CheckNote prism={p} version={v} />)).toBe("");
    }
  });
});
