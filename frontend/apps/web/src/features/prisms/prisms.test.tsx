import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import type { PrismDetailDto, PrismDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { MarkdownView, PrismPreview } from "./PrismPreview";
import { PrismStudio } from "./PrismStudio";
import { PrismsGallery, promptBrief } from "./PrismsGallery";
import {
  createPrismFrom,
  filterPrisms,
  loadPrisms,
  manifestFor,
  patchVersion,
  ridsIn,
  saveVersion,
  sharePrism,
  shownVersion,
  starterBody,
  validatePrismDeck,
} from "./prismModel";

const noop = () => undefined;
const ID = "0193b5c2-0000-7000-8000-0000000000a1";

function prism(over: Partial<PrismDto> = {}): PrismDto {
  return {
    id: ID,
    title: "Q3 Pricing Page",
    kind: "html",
    latestVersion: 2,
    createdAt: "2026-11-28T08:00:00.000Z",
    ...over,
  };
}

const HTML_V1 = '<h1 data-rid="title">Pricing</h1><p data-rid="intro">Hi</p>';
const DETAIL: PrismDetailDto = {
  prism: prism(),
  versions: [
    {
      id: "v1",
      version: 1,
      bodyContent: HTML_V1,
      contentSha256: "a",
      createdAt: "",
      manifestObjectKey: "k1",
    },
    {
      id: "v2",
      version: 2,
      bodyContent: "<h1>Pricing v2</h1><script>alert(1)</script>",
      contentSha256: "b",
      createdAt: "",
      manifestObjectKey: "k2",
    },
  ],
};

const sha = (s: string) => createHash("sha256").update(s).digest("hex");

describe("prism gallery", () => {
  test("loads the list with human-friendly labels, visual covers, and zero raw renderer pills", async () => {
    const deck = prism({ id: "d", title: "Board Review", kind: "deck" });
    const { api } = mockApi(() => json({ data: [prism(), deck], nextCursor: null }));
    const all = await loadPrisms(api);
    expect(all).toHaveLength(2);
    expect(filterPrisms(all, "deck", "").map((p) => p.title)).toEqual(["Board Review"]);
    expect(filterPrisms(all, "all", "pricing").map((p) => p.title)).toEqual(["Q3 Pricing Page"]);
    expect(filterPrisms(all, "svg", "")).toEqual([]);

    const html = renderToStaticMarkup(
      <PrismsGallery
        prisms={{ kind: "ready", data: all }}
        onRetry={noop}
        onOpen={noop}
        onCreate={async () => undefined}
      />,
    );
    expect(html).toContain("Board Review");
    expect(html).toContain("Q3 Pricing Page");
    expect(html).toContain("Your Prisms");
    expect(html).toContain("Templates");
    expect(html).toContain("Design systems");
    expect(html).toContain("Slide Deck");
    expect(html).toContain("Interactive App");
    // Raw technical renderer pills must NOT clutter the gallery bar.
    for (const raw of ["HTML", "React", "Markdown", "Mermaid", "SVG"]) {
      expect(html).not.toContain(`>${raw}</button>`);
    }
  });

  test("a Prism with nothing published says so and offers no link to share", () => {
    const ready = prism({ id: "r", title: "Ready", latestVersion: 3, publishedVersion: 2 });
    const waiting = prism({ id: "w", title: "Waiting", latestVersion: 1, publishedVersion: null });
    expect(shownVersion(ready)).toBe(2);
    expect(shownVersion(waiting)).toBeNull();
    // An older server names only currentVersion.
    expect(shownVersion(prism({ latestVersion: 4, currentVersion: 3 }))).toBe(3);
    const html = renderToStaticMarkup(
      <PrismsGallery
        prisms={{ kind: "ready", data: [waiting] }}
        onRetry={noop}
        onOpen={noop}
        onCreate={async () => undefined}
      />,
    );
    expect(html).toContain("Not ready");
    expect(html).not.toContain("v1<");
  });

  test("a brief from a template keeps the template's kind as a hint", () => {
    expect(promptBrief("A pitch deck", "", "deck")).toEqual({
      prompt: "A pitch deck",
      designSystemId: null,
      kind: "deck",
    });
    expect(promptBrief("Anything", "ds-1", undefined)).toEqual({
      prompt: "Anything",
      designSystemId: "ds-1",
    });
  });

  test("Templates section renders curated specimens with Remix actions", () => {
    const html = renderToStaticMarkup(
      <PrismsGallery
        prisms={{ kind: "ready", data: [] }}
        onRetry={noop}
        onOpen={noop}
        onCreate={async () => undefined}
        initialSection="templates"
      />,
    );
    expect(html).toContain("Weekly Business Review");
    expect(html).toContain("Q3 Strategy Deck");
    expect(html).toContain("System Architecture Map");
    expect(html).toContain("Product Launch Brief");
    expect(html).toContain(">Remix<");
  });

  test("New Prism posts a starter body with a real SHA-256 manifest", async () => {
    const { api, seen } = mockApi((req) => json({ ...prism(), ...(req.body as object) }, 201));
    await createPrismFrom(api, { title: "Launch page", kind: "html" });
    const body = seen[0]?.body as {
      title: string;
      kind: string;
      bodyContent: string;
      entryFile: string;
      files: { path: string; sha256Hex: string; sizeBytes: number; contentType: string }[];
    };
    expect(seen[0]?.path).toBe("/v1/prisms");
    expect(body.title).toBe("Launch page");
    expect(body.kind).toBe("html");
    expect(body.entryFile).toBe("index.html");
    expect(body.bodyContent).toContain("Launch page");
    expect(body.files).toEqual([
      {
        path: "index.html",
        contentType: "text/html",
        sizeBytes: Buffer.byteLength(body.bodyContent),
        sha256Hex: sha(body.bodyContent),
      },
    ]);
  });

  test("Motion creation sends a client key; other kinds stay unkeyed", async () => {
    const { api, seen } = mockApi((req) => json({ ...prism(), ...(req.body as object) }, 201));
    await createPrismFrom(api, { title: "Launch film", kind: "motion" });
    await createPrismFrom(api, {
      title: "Launch film",
      kind: "motion",
      idempotencyKey: "motion-retry-key",
    });
    await createPrismFrom(api, { title: "Launch page", kind: "html" });
    expect(seen[0]?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(seen[1]?.headers.get("Idempotency-Key")).toBe("motion-retry-key");
    expect(seen[2]?.headers.get("Idempotency-Key")).toBeNull();
  });

  test("manifest digests the UTF-8 bytes, including non-ASCII", async () => {
    const [entry] = await manifestFor("markdown", "# Harga — Rp");
    expect(entry?.sha256Hex).toBe(sha("# Harga — Rp"));
    expect(entry?.sizeBytes).toBe(Buffer.byteLength("# Harga — Rp"));
  });

  test("New Prism modal opens prompt-first when chat brief creation is wired, and empty gallery shows templates", () => {
    const html = renderToStaticMarkup(
      <PrismsGallery
        prisms={{ kind: "ready", data: [] }}
        onRetry={noop}
        onOpen={noop}
        onCreate={async () => undefined}
        onCreateWithPrompt={noop}
        initialCreateOpen
      />,
    );
    expect(html).toContain("What would you like to make?");
    expect(html).toContain("Create with AI");
    expect(html).toContain("Start from a blank canvas");
    expect(html).toContain("Weekly Business Review");
  });
});

describe("prism studio", () => {
  const studio = (tab: "ask" | "source") =>
    renderToStaticMarkup(
      <PrismStudio
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        prismId={ID}
        onBack={noop}
        onDeleted={noop}
        initialDetail={DETAIL}
        initialTab={tab}
      />,
    );

  test("renders the latest version in a script-only sandbox, never same-origin", () => {
    const html = studio("ask");
    // The compiled bundle runs scripts, but never with the app's origin.
    expect(html).toContain('sandbox="allow-scripts"');
    expect(html).not.toContain("allow-same-origin");
    expect(html).toContain('title="Q3 Pricing Page preview"');
    expect(html).toContain('aria-label="Prism menu"');
    expect(html).toContain(">v2<");
    expect(html).not.toContain("<select");
    expect(html).toContain(">Share<");
    expect(html).not.toContain("Validate Deck");
    expect(html).not.toMatch(/<script>alert/);
    expect(html).toContain("pz-split");
    expect(html).toContain('aria-label="Ask agent to edit"');
    expect(html).toContain("saves it as v3");
    expect(html).toContain("Edit in chat");
    expect(html).not.toContain("Edit requests");
    expect(html).not.toContain("pz-ask__composer");
  });

  test("source tab offers Save of the next version", () => {
    expect(studio("source")).toContain("Save v3");
  });

  test("Save posts a new version with only its body; patch posts a rid op", async () => {
    const { api, seen } = mockApi(() => json(DETAIL.versions[1], 201));
    await saveVersion(api, ID, "<h1>v3</h1>");
    await patchVersion(api, ID, HTML_V1, "intro", "Hello");
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      `POST /v1/prisms/${ID}/versions`,
      `POST /v1/prisms/${ID}/versions`,
    ]);
    // The server describes the stored file itself.
    expect(seen[0]?.body).toEqual({ bodyContent: "<h1>v3</h1>" });
    expect(seen[1]?.body).toEqual({
      baseHtml: HTML_V1,
      patch: [{ rid: "intro", replaceInnerHtml: "Hello" }],
    });
    expect(ridsIn(HTML_V1)).toEqual(["title", "intro"]);
  });

  test("Share returns the public link and a signed preview for the version", async () => {
    const { api, seen } = mockApi((req) =>
      req.path.endsWith("/public-links")
        ? json({ url: "https://p.example/s/tok", token: "tok", version: 2, expiresAt: null }, 201)
        : json({ previewUrl: "https://p.example/pv?sig=1", cspPolicy: "x", expiresAtUnix: 1 }),
    );
    const links = await sharePrism(api, ID, 2);
    expect(links).toEqual({
      publicUrl: "https://p.example/s/tok",
      previewUrl: "https://p.example/pv?sig=1",
      expiresAt: null,
      version: 2,
    });
    const preview = seen.find((r) => r.path.endsWith("/preview-url"));
    expect(preview?.body).toEqual({ version: 2 });
    expect(seen.find((r) => r.path.endsWith("/public-links"))?.body).toEqual({ version: 2 });
  });

  test("deck validation parses the body and reports bad JSON without a call", async () => {
    const { api, seen } = mockApi(() =>
      json({ valid: true, layoutOk: true, layoutViolations: [], deckError: null }),
    );
    expect(await validatePrismDeck(api, "{not json")).toEqual({ kind: "invalid-json" });
    expect(seen).toHaveLength(0);
    const check = await validatePrismDeck(api, starterBody("deck", "Board"));
    expect(check.kind).toBe("checked");
    expect(seen[0]?.path).toBe("/v1/sandbox/validate-deck");
    expect(seen[0]?.body).toMatchObject({ deck: { title: "Board" } });
  });

  test("delete calls DELETE /v1/prisms/{id}", async () => {
    const { api, seen } = mockApi(() => new Response(null, { status: 204 }));
    await api.deletePrism(ID);
    expect(seen[0]?.method).toBe("DELETE");
    expect(seen[0]?.path).toBe(`/v1/prisms/${ID}`);
  });

  test("non-HTML kinds render as escaped text, never as markup", () => {
    const md = renderToStaticMarkup(<MarkdownView body={"# Title\n\n- one\n- two\n\n<b>x</b>"} />);
    expect(md).toContain("<h1><span>Title</span></h1>");
    expect(md).toContain("<li><span>one</span></li>");
    expect(md).toContain("&lt;b&gt;x&lt;/b&gt;");
    expect(md).not.toContain("<b>x</b>");
    expect(renderToStaticMarkup(<MarkdownView body="#tag only" />)).toContain(
      "<p><span>#tag only</span></p>",
    );
    const deck = renderToStaticMarkup(
      <PrismPreview kind="deck" title="Board" body={starterBody("deck", "Board")} />,
    );
    expect(deck).toContain('<h2 class="dk-h1">Board</h2>');
    const code = renderToStaticMarkup(<PrismPreview kind="react" title="x" body="<App/>" />);
    expect(code).toContain("&lt;App/&gt;");
    expect(code).not.toContain("<iframe");
  });

  test("a saved Markdown preview uses the server-rendered page for handle resolution", () => {
    const offline = apiWithFetch(async () => errorEnvelope(500, "x", "x"));
    const html = renderToStaticMarkup(
      <PrismPreview
        kind="markdown"
        title="Doc"
        body={"# Title\n\n![Shot](asset:a2)"}
        api={offline}
        prismId={ID}
        version={1}
      />,
    );
    expect(html).toContain('class="pc-frame"');
  });
});
