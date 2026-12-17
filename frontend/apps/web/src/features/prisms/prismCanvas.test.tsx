import { describe, expect, test } from "bun:test";
import type { PrismDetailDto, PrismKind, RunPrismCodeResponse } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { CodeRunner } from "./CodeRunner";
import { OldVersionFix } from "./OldVersionFix";
import { type CanvasTab, PrismCanvas } from "./PrismCanvas";
import { PrismCanvasPane } from "./PrismCanvasPane";
import { PrismCommentDrawer } from "./PrismCommentDrawer";
import { ConsoleBar, FramePreview } from "./PrismPreview";
import { MOTION_PUBLIC_LINK_REASON, SharePopover } from "./SharePopover";
import { SvgViewer, zoomStep } from "./SvgViewer";
import { grantRequest } from "./prismAccess";
import { buildCommentsFixPayload, groupCommentThreads } from "./prismComments";
import { sharePrism } from "./prismModel";
import {
  BuildFailedError,
  EMPTY_CONSOLE,
  type ViewportId,
  codeLanguageOf,
  consoleReducer,
  fixContext,
  fixPrompt,
  loadExportableHtml,
  loadRenderedHtml,
  needsVersionChoice,
  parseBridgeMessage,
  peekRenderedHtml,
  runCode,
  runSummary,
  svgSize,
  themedSvg,
} from "./prismRuntime";

const ID = "0193b5c2-0000-7000-8000-0000000000c1";
const offline = apiWithFetch(async () => errorEnvelope(500, "x", "x"));

function detail(kind: PrismKind, bodies: string[]): PrismDetailDto {
  return {
    prism: { id: ID, title: "Demo", kind, latestVersion: bodies.length, createdAt: "" },
    versions: bodies.map((bodyContent, i) => ({
      id: `v${i + 1}`,
      version: i + 1,
      bodyContent,
      contentSha256: "",
      createdAt: "",
      manifestObjectKey: "",
    })),
  };
}

function canvas(
  kind: PrismKind,
  bodies: string[],
  opts: { tab?: CanvasTab; viewport?: ViewportId; selected?: number } = {},
) {
  return renderToStaticMarkup(
    <PrismCanvas
      api={offline}
      detail={detail(kind, bodies)}
      selected={opts.selected ?? null}
      onSelect={() => undefined}
      mode="pane"
      initialTab={opts.tab ?? "preview"}
      initialViewport={opts.viewport ?? "desktop"}
      onClose={() => undefined}
      onExpand={() => undefined}
    />,
  );
}

describe("PrismCanvas toolbar and tabs", () => {
  test("shows minimal Claude-style title pill, Preview | Code tabs, Comments, Share, and Close", () => {
    const html = canvas("react", ["a", "b", "c"], { selected: 2 });
    expect(html).toContain('data-version="2"');
    expect(html).toContain('aria-label="Rename Demo"');
    expect(html).toContain('aria-label="Prism menu"');
    expect(html).toContain(">v2</span>");
    expect(html).not.toContain("<select");
    for (const t of ["Preview", "Code"]) expect(html).toContain(`>${t}</button>`);
    expect(html).toContain('aria-selected="true" class="pc-tab">Preview');
    expect(html).toContain('aria-label="Comments"');
    expect(html).toContain(">Share</button>");
    expect(html).toContain('aria-label="Close canvas"');
  });

  test("the live preview is a script-only sandbox, never same-origin", () => {
    for (const kind of ["react", "html", "mermaid"] as const) {
      const html = canvas(kind, ["x"]);
      expect(html).toContain('sandbox="allow-scripts"');
      expect(html).not.toContain("allow-same-origin");
    }
  });

  test("Code shows the selected version with line numbers, escaped", () => {
    const html = canvas("html", ["<p>one</p>", "<b>two</b>\n<i>three</i>"], { tab: "code" });
    expect(html).toContain('data-n="1"');
    expect(html).toContain('data-n="2"');
    expect(html).toContain("&lt;b&gt;two&lt;/b&gt;");
    expect(html).not.toContain("<b>two</b>");
  });

  test("Diff compares the selected version with the one before it", () => {
    const html = canvas("markdown", ["alpha\nbeta", "alpha\ngamma"], { tab: "diff" });
    expect(html).toContain("v1 → v2");
    expect(html).toContain("pc-diff__row--del");
    expect(html).toContain("pc-diff__row--add");
    expect(html).toContain(">beta</span>");
    expect(html).toContain(">gamma</span>");
    expect(html).toContain(">+1</span>");
    const first = canvas("markdown", ["alpha", "beta"], { tab: "diff", selected: 1 });
    expect(first).toContain("v1 is the first version");
  });

  test("viewport presets size the device: desktop fills, tablet 768px, mobile 390px", () => {
    expect(canvas("html", ["x"])).toContain('data-width="full"');
    expect(canvas("html", ["x"], { viewport: "tablet" })).toContain("width:768px");
    const mobile = canvas("react", ["x"], { viewport: "mobile" });
    expect(mobile).toContain("width:390px");
    expect(mobile).toContain('aria-pressed="true" aria-label="Mobile · 390px"');
    expect(canvas("deck", ['{"title":"d","slides":[]}'])).not.toContain('aria-label="Viewport"');
    expect(canvas("code", ["print(1)"])).not.toContain("Mobile · 390px");
  });

  test("the chat pane shows a skeleton until the Prism loads", () => {
    const html = renderToStaticMarkup(
      <PrismCanvasPane
        api={offline}
        target={{ type: "prism", prismId: ID, version: 1 }}
        onClose={() => undefined}
      />,
    );
    expect(html).toContain('aria-label="Artifact canvas"');
    expect(html).toContain("pc-skeleton");
  });
});

describe("iframe bridge → console → Fix with AI", () => {
  test("only well-formed rantai-prism messages are accepted", () => {
    expect(parseBridgeMessage({ source: "other", type: "error", message: "x" })).toBeNull();
    expect(parseBridgeMessage("rantai-prism")).toBeNull();
    expect(parseBridgeMessage({ source: "rantai-prism", type: "eval", code: "x" })).toBeNull();
    expect(parseBridgeMessage({ source: "rantai-prism", type: "svg", svg: "<img/>" })).toBeNull();
    expect(
      parseBridgeMessage({ source: "rantai-prism", type: "error", message: "boom", line: 3 }),
    ).toEqual({ type: "error", message: "boom", line: 3 });
    expect(parseBridgeMessage({ source: "rantai-prism", type: "console", level: "x" })).toEqual({
      type: "console",
      level: "log",
      message: "",
    });
  });

  test("errors accumulate and surface Fix with AI with the error text", () => {
    let state = consoleReducer(EMPTY_CONSOLE, { type: "console", level: "log", message: "hi" });
    state = consoleReducer(state, { type: "error", message: "x is not defined", line: 12 });
    state = consoleReducer(state, { type: "ready" });
    expect(state.errors).toEqual(["x is not defined (line 12)"]);
    expect(state.entries.map((e) => e.level)).toEqual(["log", "error"]);
    const html = renderToStaticMarkup(
      <ConsoleBar state={state} onFix={() => undefined} initialOpen />,
    );
    expect(html).toContain("1 error");
    expect(html).toContain("Fix with AI");
    expect(html).toContain("x is not defined (line 12)");
    expect(
      renderToStaticMarkup(<ConsoleBar state={EMPTY_CONSOLE} onFix={() => undefined} />),
    ).not.toContain("Fix with AI");
  });

  test("the fix prompt names the version and the error, and no raw tag", () => {
    const req = {
      prismId: ID,
      title: "Counter",
      kind: "react",
      version: 2,
      error: "boom",
    } as const;
    const prompt = fixPrompt({ ...req, owned: true });
    expect(prompt).toContain('"Counter" (v2) fails with');
    expect(prompt).toContain("boom");
    expect(prompt).not.toContain("rantai-artifact");
    const prismIntent = { edit: { prismId: ID, version: 2 } };
    expect(fixContext({ ...req, owned: true })).toEqual({ prismIds: [], prismIntent });
    expect(fixContext({ ...req, owned: false })).toEqual({
      prismIds: [],
      prismRefs: [{ prismId: ID, version: 2 }],
    });
  });

  test("fixing an older version asks first, and restoring says so to the server", () => {
    const req = {
      prismId: ID,
      title: "C",
      kind: "react",
      version: 2,
      error: "e",
      owned: true,
    } as const;
    expect(needsVersionChoice(req, 4)).toBe(true);
    expect(needsVersionChoice(req, 2)).toBe(false);
    expect(needsVersionChoice({ ...req, owned: false }, 4)).toBe(false);
    expect(fixContext({ ...req, restore: true }).prismIntent).toEqual({
      edit: { prismId: ID, version: 2, restore: true },
    });
    const html = renderToStaticMarkup(
      <OldVersionFix
        version={2}
        head={4}
        onFixHead={() => undefined}
        onRestore={() => undefined}
        onCancel={() => undefined}
      />,
    );
    expect(html).toContain("Fix v4");
    expect(html).toContain("Restore v2 and fix");
    expect(html).toContain("becomes v5");
  });

  test("compiled HTML is passed through srcDoc into the sandbox", () => {
    const html = renderToStaticMarkup(
      <FramePreview
        api={offline}
        prismId={ID}
        version={1}
        kind="react"
        title="Counter"
        width={null}
        initialHtml="<!doctype html><button>+1</button>"
      />,
    );
    expect(html).toContain('srcDoc="&lt;!doctype html&gt;&lt;button&gt;+1&lt;/button&gt;"');
    expect(html).not.toContain("pc-skeleton");
  });
});

const RUN: RunPrismCodeResponse = {
  exitCode: 0,
  timedOut: false,
  durationMs: 280,
  language: "python",
  stdout: "mean = 4.5\n",
  stderr: "",
  outputs: [
    {
      fileId: "f1",
      filename: "plot.png",
      mimeType: "image/png",
      sizeBytes: 2048,
      contentUrl: "/v1/files/f1/content",
    },
  ],
};

describe("Run in Sandbox", () => {
  test("posts the exact version and chosen language", async () => {
    const { api, seen } = mockApi(() => json(RUN));
    await runCode(api, ID, 3, "python");
    expect(seen[0]).toMatchObject({ method: "POST", path: `/v1/prisms/${ID}/run` });
    expect(seen[0]?.body).toEqual({ version: 3, language: "python" });
  });

  test("passes optional sessionId and resetSession when provided", async () => {
    const { api, seen } = mockApi(() =>
      json({ ...RUN, backend: "cubesandbox", sessionReused: true }),
    );
    const res = await runCode(api, ID, 3, "python", { sessionId: "conv-1", resetSession: true });
    expect(seen[0]?.body).toEqual({
      version: 3,
      language: "python",
      sessionId: "conv-1",
      resetSession: true,
    });
    expect(res.sessionReused).toBe(true);
    expect(res.backend).toBe("cubesandbox");
  });

  test("renders KVM session badge and Reset VM control when backend is cubesandbox", () => {
    const html = renderToStaticMarkup(
      <CodeRunner
        api={offline}
        prismId={ID}
        version={1}
        body="print(1)"
        initialLanguage="python"
        fileUrl={(u) => `https://api.example${u}`}
        initialResult={{ ...RUN, backend: "cubesandbox", sessionReused: true }}
      />,
    );
    expect(html).toContain("KVM · Reused");
    expect(html).toContain("Reset VM");
  });

  test("renders the exit badge, stdout and generated PNG output", () => {
    const html = renderToStaticMarkup(
      <CodeRunner
        api={offline}
        prismId={ID}
        version={1}
        body="print(1)"
        initialLanguage="python"
        fileUrl={(u) => `https://api.example${u}`}
        initialResult={RUN}
        onFix={() => undefined}
      />,
    );
    expect(html).toContain("Run in Sandbox");
    expect(html).toContain("Exit 0 · 280ms");
    expect(html).toContain("mean = 4.5");
    expect(html).toContain('<img src="https://api.example/v1/files/f1/content" alt="plot.png"');
    expect(html).toContain('download="plot.png"');
    expect(html).toContain("2.0 KB");
    expect(html).toContain('aria-pressed="true" class="pc-seg__btn">Python');
    expect(html).not.toContain("Fix with AI");
  });

  test("a run says what was not kept, and that a cut-off one did not end", () => {
    const show = (run: Partial<RunPrismCodeResponse>) =>
      renderToStaticMarkup(
        <CodeRunner
          api={offline}
          prismId={ID}
          version={1}
          body="print(1)"
          initialLanguage="python"
          fileUrl={(u) => u}
          initialResult={{ ...RUN, ...run }}
        />,
      );
    expect(show({})).not.toContain("pc-term__note");
    const partial = show({
      isPartial: true,
      skippedOutputs: [{ filename: "raw.bin", reason: "unsupported_type" }],
    });
    expect(partial).toContain("raw.bin</span> (file type not supported)");
    expect(partial).toContain("Exit 0");
    const cut = show({ isIncomplete: true, exitCode: -1, stdout: "", outputs: [] });
    expect(cut).toContain("Cut off · 280ms");
    expect(cut).toContain("The connection to the sandbox was lost");
    expect(cut).not.toContain("finished without printing");
  });

  test("a failed run offers Fix with AI", () => {
    const failed = { ...RUN, exitCode: 1, stderr: "NameError: x", outputs: [] };
    const html = renderToStaticMarkup(
      <CodeRunner
        api={offline}
        prismId={ID}
        version={1}
        body="print(x)"
        initialLanguage="python"
        fileUrl={(u) => u}
        initialResult={failed}
        onFix={() => undefined}
      />,
    );
    expect(html).toContain("Exit 1 · 280ms");
    expect(html).toContain("NameError: x");
    expect(html).toContain("Fix with AI");
  });

  test("summaries and runtime detection", () => {
    expect(runSummary({ exitCode: 0, timedOut: false, durationMs: 1500 })).toBe("Exit 0 · 1.5s");
    expect(runSummary({ exitCode: 137, timedOut: true, durationMs: 10000 })).toBe(
      "Timed out · 10.0s",
    );
    expect(codeLanguageOf("x", "main.ts")).toBe("typescript");
    expect(codeLanguageOf("import os\nprint(os.name)")).toBe("python");
  });
});

describe("exact-version sharing", () => {
  test("the public link is pinned to the version on screen, with the chosen TTL", async () => {
    const { api, seen } = mockApi((req) =>
      req.path.endsWith("/public-links")
        ? json({ url: "https://p.example/s/t", token: "t", version: 1, expiresAt: null }, 201)
        : errorEnvelope(500, "internal", "signing down"),
    );
    const links = await sharePrism(api, ID, 1, 3600);
    expect(seen.find((r) => r.path.endsWith("/public-links"))?.body).toEqual({
      version: 1,
      ttlSeconds: 3600,
    });
    // A failed signed preview never takes the public link down with it.
    expect(links).toEqual({
      publicUrl: "https://p.example/s/t",
      previewUrl: null,
      expiresAt: null,
      version: 1,
    });
  });

  test("Motion hides public links with one reason and keeps invites available", () => {
    const escapedReason = MOTION_PUBLIC_LINK_REASON.replace("'", "&#x27;");
    const html = renderToStaticMarkup(
      <SharePopover
        api={offline}
        prismId={ID}
        version={1}
        title="Sola"
        kind="motion"
        initialLinks={{
          publicUrl: "https://p.example/s/stale-token",
          previewUrl: null,
          expiresAt: null,
          version: 1,
        }}
        onClose={() => undefined}
      />,
    );
    expect(html).toContain(escapedReason);
    expect(html).not.toContain("Anyone with the link");
    expect(html).not.toContain("https://p.example/s/stale-token");
    expect(html).not.toContain('aria-label="Link settings"');
    expect(html).toContain('aria-label="Invite people or groups"');
    expect(html).toContain('aria-label="Send invite"');
    expect(html).toContain("Restricted");
    const exportTab = renderToStaticMarkup(
      <SharePopover
        api={offline}
        prismId={ID}
        version={1}
        title="Sola"
        kind="motion"
        initialTab="export"
        onClose={() => undefined}
      />,
    );
    expect(exportTab).toContain(escapedReason);
    expect(exportTab).toContain("Invite people");
    expect(exportTab).not.toContain("Anyone with the link");
  });

  test("an invitation names the version on screen", () => {
    const body = {
      principalKind: "user" as const,
      email: "a@b.example",
      accessLevel: "view" as const,
    };
    expect(grantRequest(body, 2)).toEqual({ ...body, version: 2 });
  });

  test("the popover shows Share & Export tabs, RBAC people/groups, General access dropdown, and 1-click Copy link", () => {
    const before = renderToStaticMarkup(
      <SharePopover
        api={offline}
        prismId={ID}
        version={1}
        title="Taichan Solo"
        kind="react"
        initialAccess={{
          ownerUserId: "u1",
          tenantId: "t1",
          currentUserId: "u1",
          directory: [],
          grants: [
            {
              principalKind: "user",
              principalId: "u1",
              accessLevel: "admin",
              label: "Shiro Demo",
              email: "demo@rantai.local",
              isOwner: true,
            },
            {
              principalKind: "org_unit",
              principalId: "g1",
              accessLevel: "view",
              label: "Engineering",
              isOwner: false,
            },
            {
              principalKind: "email_invite",
              principalId: "inv1",
              accessLevel: "view",
              label: "partner@external.example",
              email: "partner@external.example",
              status: "pending",
              isOwner: false,
            },
          ],
        }}
        onClose={() => undefined}
      />,
    );
    expect(before).toContain("Share this prism");
    expect(before).toContain("Taichan Solo");
    expect(before).toContain("People &amp; groups with access");
    expect(before).toContain("Shiro Demo");
    expect(before).toContain("Engineering");
    expect(before).toContain("partner@external.example");
    expect(before).toContain("Pending");
    expect(before).toContain('aria-label="Invite permission"');
    expect(before).toContain('aria-label="Send invite"');
    expect(before).toContain("Restricted");
    expect(before).toContain('aria-label="General access"');
    expect(before).toContain('aria-haspopup="menu"');
    expect(before).toContain("Copy link");
    expect(before).not.toContain("<select");
    const after = renderToStaticMarkup(
      <SharePopover
        api={offline}
        prismId={ID}
        version={1}
        title="Taichan Solo"
        kind="react"
        onClose={() => undefined}
        initialLinks={{
          publicUrl: "https://p.example/s/t",
          previewUrl: null,
          expiresAt: null,
          version: 1,
        }}
      />,
    );
    expect(after).toContain('value="https://p.example/s/t"');
    expect(after).toContain("Anyone with the link");
    expect(after).toContain("Anyone can open this link");
  });
});

describe("SVG viewer", () => {
  const SVG =
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 200 100"><script>alert(1)</script></svg>';

  test("a themed drawing carries its version's colours, its source does not", () => {
    const theme = { "--ds-accent": "#123abc" };
    const art = '<svg viewBox="0 0 1 1" data-x="a>b"><rect fill="var(--ds-accent)"/></svg>';
    const themed = themedSvg(art, theme);
    expect(themed).toContain('"a>b"><style>:root{--ds-accent:#123abc;}</style><rect');
    for (const same of ['<svg><rect fill="#111"/></svg>', '<svg color="var(--ds-accent)"/>']) {
      expect(themedSvg(same, theme)).toBe(same);
    }
    const d = detail("svg", [art]);
    const versions = d.versions.map((v) => ({ ...v, resolvedTheme: theme }));
    const html = renderToStaticMarkup(
      <PrismCanvas
        api={offline}
        detail={{ ...d, versions }}
        selected={1}
        onSelect={() => undefined}
        mode="pane"
      />,
    );
    expect(html).toContain(encodeURIComponent("--ds-accent:#123abc;"));
  });

  test("renders inert as an image with zoom, surfaces and exports", () => {
    const html = renderToStaticMarkup(<SvgViewer svg={SVG} title="Logo" initialSurface="dark" />);
    expect(html).toContain('<img class="pc-svg__img pc-svg__img--fit" src="data:image/svg+xml');
    // Only a viewBox: without a width of its own the image would not show at all.
    expect(html).toContain("width:min(200px, calc((100vh - 220px) * 2));aspect-ratio:200 / 100");
    expect(html).not.toContain("<script>");
    expect(html).toContain("pc-surface--dark");
    for (const l of ["Zoom out", "Zoom in", "Checkerboard", "Light", "Dark"]) {
      expect(html).toContain(`aria-label="${l}"`);
    }
    expect(html).toContain("200×100");
    expect(html).toContain(">SVG</button>");
    expect(html).toContain(">PNG</button>");
    const zoomed = renderToStaticMarkup(<SvgViewer svg={SVG} title="Logo" initialZoom={2} />);
    expect(zoomed).toContain("width:400px;height:200px");
    expect(zoomed).toContain(">200%</button>");
  });

  test("zoom steps and natural size", () => {
    expect(zoomStep("fit", 1)).toBe(1.5);
    expect(zoomStep(1, -1)).toBe(0.75);
    expect(zoomStep(4, 1)).toBe(4);
    expect(svgSize('<svg width="64" height="32">')).toEqual({ width: 64, height: 32 });
    expect(svgSize('<svg width="100%" viewBox="0 0 10 20">')).toEqual({ width: 10, height: 20 });
  });
});

describe("a build that failed", () => {
  test("is shown but never cached, and is never exported", async () => {
    const pid = "0193b5c2-0000-7000-8000-0000000000fa";
    let calls = 0;
    const { api } = mockApi(() => {
      calls += 1;
      return calls === 1
        ? new Response("<p>React build failed</p>", {
            status: 200,
            headers: { "x-prism-build-status": "failed" },
          })
        : new Response("<h1>Built</h1>", {
            status: 200,
            headers: { "x-prism-build-status": "ok" },
          });
    });
    expect(await loadRenderedHtml(api, pid, 1)).toContain("build failed");
    expect(peekRenderedHtml(pid, 1)).toBeNull();
    expect(await loadRenderedHtml(api, pid, 1)).toBe("<h1>Built</h1>");
    expect(calls).toBe(2);
    expect(peekRenderedHtml(pid, 1)).toBe("<h1>Built</h1>");
  });

  test("refuses the standalone download, and a built page downloads", async () => {
    const pid = "0193b5c2-0000-7000-8000-0000000000fb";
    const failed = mockApi(
      () => new Response("x", { status: 200, headers: { "x-prism-build-status": "failed" } }),
    );
    await expect(loadExportableHtml(failed.api, pid, 1)).rejects.toBeInstanceOf(BuildFailedError);
    const ok = mockApi(() => new Response("<h1>ok</h1>", { status: 200 }));
    expect(await loadExportableHtml(ok.api, pid, 1)).toBe("<h1>ok</h1>");
  });
});

describe("tab-switch blank-preview prevention", () => {
  test("peekRenderedHtml hydrates FramePreview synchronously on remount without srcDoc='' race", async () => {
    const pid = "0193b5c2-0000-7000-8000-0000000000f9";
    const expectedHtml = "<!doctype html><html><body><h1>Taichan Solo</h1></body></html>";
    const { api } = mockApi(() => new Response(expectedHtml, { status: 200 }));
    expect(peekRenderedHtml(pid, 1)).toBeNull();
    await loadRenderedHtml(api, pid, 1);
    expect(peekRenderedHtml(pid, 1)).toBe(expectedHtml);

    const html = renderToStaticMarkup(
      <FramePreview
        api={api}
        prismId={pid}
        version={1}
        kind="react"
        title="Taichan Solo"
        width={null}
      />,
    );
    expect(html).toContain("Taichan Solo");
    expect(html).not.toContain('srcDoc=""');
    expect(html).not.toContain("Compiling React");
  });
});

describe("Prism comments & AI-fix loop", () => {
  const sampleComments = [
    {
      id: "c1",
      prismId: ID,
      version: 2,
      authorLabel: "partner@external.example",
      authorEmail: "partner@external.example",
      anchorKind: "element",
      anchor: { xPct: 42.5, yPct: 18, selector: "button.cta", quotedText: "Order now" },
      body: "Increase contrast on mobile",
      status: "open",
      createdAt: "2026-11-30T09:00:00Z",
    },
    {
      id: "c2",
      prismId: ID,
      version: 2,
      parentId: "c1",
      authorUserId: "u1",
      authorLabel: "Shiro Demo",
      authorEmail: "demo@rantai.local",
      anchorKind: "general",
      anchor: {},
      body: "On it, darkening CTA fill",
      status: "open",
      createdAt: "2026-11-30T09:01:00Z",
    },
  ];

  test("parses iframe pick messages and formats single/batch AI review prompts", () => {
    expect(
      parseBridgeMessage({
        source: "rantai-prism",
        type: "pick",
        xPct: 140,
        yPct: -5,
        selector: "header > button.cta",
        tagName: "button",
        quotedText: "Order now",
      }),
    ).toEqual({
      type: "pick",
      xPct: 100,
      yPct: 0,
      selector: "header > button.cta",
      tagName: "button",
      quotedText: "Order now",
      openTag: "",
      nth: undefined,
      of: undefined,
    });

    const threads = groupCommentThreads(sampleComments);
    expect(threads).toHaveLength(1);
    expect(threads[0]?.replies).toHaveLength(1);
    const payload = buildCommentsFixPayload("Taichan Solo", "react", 2, "", threads, [
      "TypeError: x is undefined",
    ]);
    expect(payload).toContain("selector: button.cta");
    expect(payload).toContain("Increase contrast on mobile");
    expect(payload).toContain("Reply (Shiro Demo)");
    expect(payload).toContain("TypeError: x is undefined");
    const prompt = fixPrompt({
      prismId: ID,
      title: "Taichan Solo",
      kind: "react",
      version: 2,
      owned: true,
      error: payload,
      mode: "comments",
    });
    expect(prompt).toContain("Address every review comment above");
  });

  test("drawer shows Ask AI to fix & Fix all for editors, hides them for read-only viewers", () => {
    const editorHtml = renderToStaticMarkup(
      <PrismCommentDrawer
        comments={sampleComments}
        version={2}
        canResolve
        canFixWithAi
        needsReview={new Set()}
        currentUserId="u1"
        activeCommentId="c1"
        pendingAnchor={null}
        commentMode={false}
        canPinPreview
        busy={false}
        onSelectComment={() => undefined}
        onClearAnchor={() => undefined}
        onTogglePinMode={() => undefined}
        onCreate={async () => true}
        onSetStatus={async () => undefined}
        onDelete={async () => undefined}
        onAskAiFix={() => undefined}
        onClose={() => undefined}
      />,
    );
    expect(editorHtml).toContain("Open (1)");
    expect(editorHtml).toContain("Invited");
    expect(editorHtml).toContain("Ask AI to fix");
    expect(editorHtml).toContain("Fix all");
    expect(editorHtml).toContain("Resolve");

    const viewerHtml = renderToStaticMarkup(
      <PrismCommentDrawer
        comments={sampleComments}
        version={2}
        canResolve={false}
        canFixWithAi
        needsReview={new Set()}
        currentUserId="u2"
        activeCommentId={null}
        pendingAnchor={null}
        commentMode={false}
        canPinPreview
        busy={false}
        onSelectComment={() => undefined}
        onClearAnchor={() => undefined}
        onTogglePinMode={() => undefined}
        onCreate={async () => true}
        onSetStatus={async () => undefined}
        onDelete={async () => undefined}
        onAskAiFix={() => undefined}
        onClose={() => undefined}
      />,
    );
    expect(viewerHtml).toContain("Increase contrast on mobile");
    expect(viewerHtml).not.toContain("Ask AI to fix");
    expect(viewerHtml).not.toContain("Fix all");
  });

  test("a comment whose place is unsure waits for a new pin; a pin keeps its version", () => {
    const html = renderToStaticMarkup(
      <PrismCommentDrawer
        comments={sampleComments}
        version={3}
        canResolve
        canFixWithAi
        needsReview={new Set(["c1"])}
        currentUserId="u1"
        activeCommentId={null}
        pendingAnchor={{ kind: "element", anchor: { quotedText: "Buy" }, version: 2 }}
        commentMode={false}
        canPinPreview
        busy={false}
        onSelectComment={() => undefined}
        onClearAnchor={() => undefined}
        onTogglePinMode={() => undefined}
        onCreate={async () => true}
        onSetStatus={async () => undefined}
        onDelete={async () => undefined}
        onAskAiFix={() => undefined}
        onClose={() => undefined}
      />,
    );
    expect(html).toContain("Its place in v3 isn&#x27;t certain");
    expect(html).not.toContain("Ask AI to fix");
    expect(html).not.toContain("Fix all");
    expect(html).toContain("Pinned on v2");
  });
});

describe("draft canvas", () => {
  const artifact = {
    slug: "plan",
    origin: "tag" as const,
    title: "Plan",
    kind: "markdown" as const,
    language: null,
    body: "# Plan",
    streaming: false,
  };
  const pane = (unsaved: boolean) =>
    renderToStaticMarkup(
      <PrismCanvasPane
        api={offline}
        target={{ type: "draft", artifact, unsaved }}
        onClose={() => undefined}
      />,
    );

  test("says Saving only when a save is coming", () => {
    expect(pane(false)).toContain("Saving…");
    expect(pane(true)).toContain("Not saved");
    expect(pane(true)).not.toContain("Saving…");
  });
});
