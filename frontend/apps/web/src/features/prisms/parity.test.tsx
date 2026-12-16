import { describe, expect, test } from "bun:test";
import type { DesignSystemDto, PrismDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json, mockApi, sse } from "../../lib/testing";
import { seenMatchesArtifact } from "../workspace/useChatArtifacts";
import { exportDeckHtml } from "./DeckPlayer";
import { DesignSystemsPanel } from "./DesignSystemsPanel";
import { acceptFrameMessage, nextFetchGen, nextLastGood, resolveCurrentDoc } from "./PrismPreview";
import { PrismsGallery } from "./PrismsGallery";
import { SharePanel } from "./StudioPanels";
import {
  createDesignSystemFrom,
  loadDesignSystems,
  parseTokens,
  removeDesignSystem,
  tokenSwatches,
} from "./designSystems";
import { forgetRenderedHtml, loadRenderedPage } from "./prismRuntime";
import { askAgentToEdit, editPrompt, extractSource } from "./quickEdit";

const ID = "0193b5c2-0000-7000-8000-0000000000a1";
const DS: DesignSystemDto = {
  id: "0193b5c2-0000-7000-8000-0000000000d1",
  name: "Acme brand",
  tokensJson: { color: { brand: "#2f6bff", ink: "#0f172a" }, radius: { card: "12px" } },
  designRulesMd: "- Sentence case",
  createdAt: "2026-11-28T08:00:00.000Z",
  updatedAt: "2026-11-28T08:00:00.000Z",
};

describe("design systems", () => {
  test("lists, creates with parsed tokens, and deletes", async () => {
    const { api, seen } = mockApi((req) => {
      if (req.method === "GET") return json({ data: [DS] });
      if (req.method === "POST") return json({ ...DS, id: "new", ...(req.body as object) }, 201);
      return new Response(null, { status: 204 });
    });
    const list = await loadDesignSystems(api);
    expect(list).toEqual([DS]);
    const created = await createDesignSystemFrom(api, list, {
      name: " Night ",
      tokens: '{"color":{"brand":"#000"}}',
      rules: "",
    });
    expect(created?.map((d) => d.id)).toEqual(["new", DS.id]);
    expect(seen[1]?.body).toEqual({ name: "Night", tokensJson: { color: { brand: "#000" } } });
    expect(await removeDesignSystem(api, created ?? [], DS.id)).toHaveLength(1);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      "GET /v1/design-systems",
      "POST /v1/design-systems",
      `DELETE /v1/design-systems/${DS.id}`,
    ]);
  });

  test("bad tokens or a blank name never reach the server", async () => {
    const { api, seen } = mockApi(() => json({}));
    expect(parseTokens("[1,2]")).toBeNull();
    expect(parseTokens("{oops")).toBeNull();
    expect(
      await createDesignSystemFrom(api, [], { name: "x", tokens: "[]", rules: "" }),
    ).toBeNull();
    expect(
      await createDesignSystemFrom(api, [], { name: " ", tokens: "{}", rules: "" }),
    ).toBeNull();
    expect(seen).toHaveLength(0);
  });

  test("cards show swatches, rules and a delete action", () => {
    expect(tokenSwatches(DS.tokensJson)).toEqual(["#2f6bff", "#0f172a"]);
    const html = renderToStaticMarkup(
      <DesignSystemsPanel api={mockApi(() => json({})).api} initialSystems={[DS]} />,
    );
    expect(html).toContain("Acme brand");
    expect(html).toContain("background:#2f6bff");
    expect(html).toContain("- Sentence case");
    expect(html).toContain('aria-label="Delete Acme brand"');
  });

  test("the gallery has Prisms and Design systems tabs", () => {
    const prism: PrismDto = {
      id: ID,
      title: "Q3 Pricing Page",
      kind: "html",
      latestVersion: 2,
      createdAt: "2026-11-28T08:00:00.000Z",
    };
    const render = (section: "prisms" | "design-systems") =>
      renderToStaticMarkup(
        <PrismsGallery
          prisms={{ kind: "ready", data: [prism] }}
          onRetry={() => undefined}
          onOpen={() => undefined}
          onCreate={async () => undefined}
          designSystems={<p>DS-SLOT</p>}
          initialSection={section}
        />,
      );
    const tabs = [...render("prisms").matchAll(/id="pz-section-([\w-]+)"/g)].map((m) => m[1]);
    expect(tabs).toEqual(["prisms", "templates", "design-systems"]);
    expect(render("prisms")).toContain("Q3 Pricing Page");
    expect(render("prisms")).not.toContain("DS-SLOT");
    expect(render("design-systems")).toContain("DS-SLOT");
    expect(render("design-systems")).not.toContain("Q3 Pricing Page");
  });
});

describe("ask agent to edit", () => {
  test("pulls the source out of a fenced reply", () => {
    expect(extractSource("html", "Sure:\n```html\n<h1>Hi</h1>\n```\nDone")).toBe("<h1>Hi</h1>");
    const tagged = '<rantai-artifact id="a" kind="html" title="T"><h1>Hi</h1></rantai-artifact>';
    expect(extractSource("html", tagged)).toBe("<h1>Hi</h1>");
    expect(editPrompt("html", "<p>x</p>", " darker ")).toContain("Instruction: darker");
  });

  test("runs an incognito turn and saves the reply as a new version", async () => {
    const { api, seen } = mockApi((req) => {
      if (req.path === "/v1/chats") return json({ id: "chat-e", title: "t" }, 201);
      if (req.path.endsWith("/messages"))
        return sse([
          'event: delta\ndata: {"kind":"message_delta","text":"(echo)"}\n\n',
          'event: delta\ndata: {"kind":"message_delta","text":"```html\\n<h1>New</h1>\\n```"}\n\n',
          'event: done\ndata: {"kind":"run_completed"}\n\n',
        ]);
      return json({ id: "v3", version: 3, bodyContent: "<h1>New</h1>" }, 201);
    });
    const out = await askAgentToEdit(api, { id: ID, title: "Q3" }, "html", "<h1>Old</h1>", "new");
    expect(out.kind).toBe("saved");
    expect(seen[0]?.body).toEqual({ title: "Edit: Q3", isIncognito: true });
    expect(seen[2]?.path).toBe(`/v1/prisms/${ID}/versions`);
    expect(seen[2]?.body).toMatchObject({ bodyContent: "<h1>New</h1>", origin: "ai" });
    expect(seen[1]?.body).not.toHaveProperty("model");
  });

  test("an edit asks for the model that wrote the version", async () => {
    const { api, seen } = mockApi((req) => {
      if (req.path === "/v1/chats") return json({ id: "chat-m", title: "t" }, 201);
      if (req.path.endsWith("/messages"))
        return sse([
          'event: delta\ndata: {"kind":"message_delta","text":"(echo)"}\n\n',
          'event: delta\ndata: {"kind":"message_delta","text":"```html\\n<h1>New</h1>\\n```"}\n\n',
          'event: done\ndata: {"kind":"run_completed"}\n\n',
        ]);
      return json({ id: "v3", version: 3, bodyContent: "<h1>New</h1>" }, 201);
    });
    const prism = { id: ID, title: "Q3" };
    await askAgentToEdit(api, prism, "html", "<h1>Old</h1>", "new", undefined, 2, "hy4");
    expect(seen[1]?.body).toMatchObject({ model: "hy4" });
    expect(seen[2]?.body).toMatchObject({ model: "hy4", origin: "ai" });
  });

  test("default-routed Quick Edit captures resolved model from the stream and persists it", async () => {
    const { api, seen } = mockApi((req) => {
      if (req.path === "/v1/chats") return json({ id: "chat-def", title: "t" }, 201);
      return json({ id: "v3", version: 3, bodyContent: "<h1>New</h1>" }, 201);
    });
    const streamApi = {
      ...api,
      sendChatMessageStream: async (
        _chatId: string,
        body: Record<string, unknown>,
        onEvent: (event: Record<string, unknown>) => void,
      ) => {
        seen.push({
          method: "POST",
          path: "/v1/chats/chat-def/messages",
          body,
          headers: new Headers(),
        });
        onEvent({ type: "delta", id: null, text: "(echo)" });
        onEvent({ type: "delta", id: null, text: "```html\n<h1>New</h1>\n```" });
        onEvent({
          type: "done",
          id: null,
          userMessageId: null,
          assistantMessageId: null,
          model: "hy4-flash",
        });
        return { runId: null, lastEventId: null, outcome: "done" as const };
      },
    } as typeof api;
    const out = await askAgentToEdit(
      streamApi,
      { id: ID, title: "Q3" },
      "html",
      "<h1>Old</h1>",
      "new",
      undefined,
      2,
      null,
    );
    expect(out.kind).toBe("saved");
    expect(seen[1]?.body).not.toHaveProperty("model");
    expect(seen[2]?.body).toMatchObject({ model: "hy4-flash", origin: "ai" });
  });

  test("code Prisms reject conflicting runtime fences, tagged prose, and ambiguous-body swaps", async () => {
    expect(
      extractSource(
        "code",
        '<rantai-artifact kind="code">Sorry, I cannot edit that.</rantai-artifact>',
        "python",
      ),
    ).toBeNull();
    expect(
      extractSource(
        "code",
        '<rantai-artifact kind="code">Sorry, I cannot edit that.</rantai-artifact>',
      ),
    ).toBeNull();
    expect(
      extractSource(
        "code",
        '<rantai-artifact kind="code" language="python">Sorry, I cannot edit that.</rantai-artifact>',
        "python",
      ),
    ).toBeNull();
    expect(
      extractSource("code", "```python\nSorry, I cannot edit that.\n```", "python"),
    ).toBeNull();
    // Ambiguous Python Prism (`x = 1`) must reject a JS fence when stored language/entryFile is Python.
    const { api, seen } = mockApi((req) => {
      if (req.path === "/v1/chats") return json({ id: "chat-py", title: "t" }, 201);
      if (req.path.endsWith("/messages"))
        return sse([
          'event: delta\ndata: {"kind":"message_delta","text":"(echo)"}\n\n',
          'event: delta\ndata: {"kind":"message_delta","text":"```js\\nconsole.log(1)\\n```"}\n\n',
          'event: done\ndata: {"kind":"run_completed"}\n\n',
        ]);
      return json({ id: "v2", version: 2, bodyContent: "console.log(1)" }, 201);
    });
    const out = await askAgentToEdit(
      api,
      { id: ID, title: "Py" },
      "code",
      "x = 1",
      "print 1",
      undefined,
      1,
      null,
      null,
      "main.py",
    );
    expect(out.kind).toBe("failed");
    expect(seen.some((r) => r.path.endsWith("/versions"))).toBe(false);
  });

  test("code Prisms reject conflicting runtime fences and unlabelled prose replies", () => {
    expect(extractSource("code", "```python\nprint(1)\n```", "python")).toBe("print(1)");
    expect(extractSource("code", "```py\nprint(1)\n```", "python")).toBe("print(1)");
    expect(extractSource("code", "```javascript\nconsole.log(1)\n```", "python")).toBeNull();
    expect(extractSource("code", "```js\nconsole.log(1)\n```", "python")).toBeNull();
    expect(extractSource("code", "```ts\nconst x: number = 1;\n```", "python")).toBeNull();
    expect(extractSource("code", "```text\nprint(1)\n```", "python")).toBeNull();
    expect(extractSource("code", "```\nSorry, I cannot edit that.\n```", "python")).toBeNull();
    expect(extractSource("code", "```\nconsole.log(1)\n```", "python")).toBeNull();
    expect(extractSource("code", "```\ndef add(a, b):\n  return a + b\n```", "python")).toBe(
      "def add(a, b):\n  return a + b",
    );
    expect(extractSource("code", "```js\nconsole.log(1)\n```", "javascript")).toBe(
      "console.log(1)",
    );
    expect(extractSource("code", "```python\nprint(1)\n```", "javascript")).toBeNull();
    expect(extractSource("code", "```ts\nconst x: number = 1;\n```", "javascript")).toBeNull();
    expect(
      extractSource("code", "```\ndef add(a, b):\n  return a + b\n```", "javascript"),
    ).toBeNull();
    expect(
      extractSource("code", "```\nHere is a plain explanation.\n```", "javascript"),
    ).toBeNull();
    // Explicit runtime labels on inner fences inside `<rantai-artifact kind="code">` are enforced.
    expect(
      extractSource(
        "code",
        '<rantai-artifact kind="code">\n```typescript\nconst x: number = 1;\n```\n</rantai-artifact>',
        "javascript",
      ),
    ).toBeNull();
    expect(
      extractSource(
        "code",
        '<rantai-artifact kind="code">\n```javascript\nalert(1);\n```\n</rantai-artifact>',
        "python",
      ),
    ).toBeNull();
    expect(
      extractSource(
        "code",
        '<rantai-artifact kind="code">\n```python\nprint(1)\n```\n</rantai-artifact>',
        "python",
      ),
    ).toBe("print(1)");
  });

  test("a document with its own code blocks comes back whole", () => {
    const doc = "# Demo\n```js\nrun();\n```\n\nAfter.";
    const fence = /Reply .* with (`+),/.exec(editPrompt("markdown", doc, "x"))?.[1] ?? "";
    expect(fence).toBe("````");
    expect(extractSource("markdown", `${fence}markdown\n${doc}\n${fence}`)).toBe(doc);
    expect(extractSource("markdown", `\`\`\`markdown\n${doc}\n\`\`\``)).toBe(doc);
  });

  test("anything but one whole document of the kind is refused", () => {
    for (const reply of [
      "  ",
      "I need more information.",
      "```html\n<h1>Hel",
      "```html\n<h1>A</h1>\n```\nor\n```html\n<h1>B</h1>\n```",
      "```html\nplain words\n```",
      '<rantai-artifact id="a" kind="html" title="T"><h1>Hel',
      '<rantai-artifact id="a" kind="svg" title="T"><svg></svg></rantai-artifact>',
    ]) {
      expect(extractSource("html", reply)).toBeNull();
    }
    expect(extractSource("deck", '```json\n{"slides": 1}\n```')).toBeNull();
  });

  test("a reply of another kind is refused even when it is one whole block", () => {
    const app = "export default function App() {\n  return <p>Hi</p>;\n}";
    expect(extractSource("react", `\`\`\`tsx\n${app}\n\`\`\``)).toBe(app);
    expect(extractSource("react", "```tsx\nconst a = <p/>;\n```")).toBeNull();
    expect(extractSource("react", `\`\`\`html\n${app}\n\`\`\``)).toBeNull();
    const flow = "%%{init: {}}%%\nflowchart LR\n  A-->B";
    expect(extractSource("mermaid", `\`\`\`mermaid\n${flow}\n\`\`\``)).toBe(flow);
    expect(extractSource("mermaid", "```\nA then B\n```")).toBeNull();
    expect(extractSource("markdown", "```html\n<!doctype html><html></html>\n```")).toBeNull();
    expect(extractSource("markdown", "```\n<!doctype html><html></html>\n```")).toBeNull();
    expect(extractSource("code", "```python\nprint(1)\n```")).toBe("print(1)");
    expect(extractSource("code", "```html\n<h1>x</h1>\n```")).toBeNull();
    expect(extractSource("html", "```python\n<h1>x</h1>\n```")).toBeNull();
    expect(extractSource("html", "```html\na < b and c > d\n```")).toBeNull();
    expect(extractSource("svg", "```html\n<svg viewBox='0 0 1 1'></svg>\n```")).not.toBeNull();
  });

  test("a reply that ended early, was withdrawn or was masked saves nothing", async () => {
    const whole =
      'event: delta\ndata: {"kind":"message_delta","text":"```html\\n<h1>New</h1>\\n```"}\n\n';
    const RETRACT = 'event: retract\ndata: {"reason_code":"policy","slot":0}\n\n';
    const REDACT = 'event: redact\ndata: {"start":1,"end":2,"label":"PHONE","slot":0}\n\n';
    const CANCELLED = "event: cancelled\ndata: {}\n\n";
    const done = 'event: done\ndata: {"kind":"run_completed"}\n\n';
    const run = async (frames: string[]) => {
      const { api, seen } = mockApi((req) => {
        if (req.path === "/v1/chats") return json({ id: "chat-e", title: "t" }, 201);
        if (req.path.endsWith("/messages"))
          return sse([
            'event: delta\ndata: {"kind":"message_delta","text":"(echo)"}\n\n',
            ...frames,
          ]);
        return json({ id: "v3", version: 3, bodyContent: "" }, 201);
      });
      const out = await askAgentToEdit(api, { id: ID, title: "Q3" }, "html", "<p/>", "x");
      return [out.kind, seen.some((r) => r.path.endsWith("/versions"))];
    };
    expect(await run([whole, done])).toEqual(["saved", true]);
    expect(await run([whole])).toEqual(["failed", false]);
    expect(await run([whole, RETRACT, done])).toEqual(["failed", false]);
    expect(await run([whole, REDACT, done])).toEqual(["failed", false]);
    expect(await run([whole, CANCELLED])).toEqual(["failed", false]);
  });

  test("a failed chat saves nothing", async () => {
    const { api, seen } = mockApi(() => errorEnvelope(503, "unavailable", "down"));
    const out = await askAgentToEdit(api, { id: ID, title: "Q3" }, "html", "<h1>Old</h1>", "x");
    expect(out.kind).toBe("failed");
    expect(seen.some((r) => r.path.endsWith("/versions"))).toBe(false);
  });
});

describe("share popover", () => {
  test("shows the public /s/ link with a Copy button", () => {
    const html = renderToStaticMarkup(
      <SharePanel
        links={{
          publicUrl: "https://p.example/s/tok",
          previewUrl: "https://p.example/pv",
          expiresAt: null,
          version: 2,
        }}
        onClose={() => undefined}
      />,
    );
    expect(html).toContain('value="https://p.example/s/tok"');
    expect(html).toContain('aria-label="Copy public link"');
    expect(html).toContain(">Copy<");
  });
});

describe("preview transition & deck export guards", () => {
  test("acceptFrameMessage rejects empty, stale-version, stale-prism, and superseded-buildGen frames", async () => {
    expect(acceptFrameMessage(null, { prismId: ID, version: 2 })).toBe(false);
    expect(acceptFrameMessage({ prismId: ID, version: 1 }, { prismId: ID, version: 2 })).toBe(
      false,
    );
    expect(acceptFrameMessage({ prismId: "other", version: 2 }, { prismId: ID, version: 2 })).toBe(
      false,
    );
    expect(acceptFrameMessage({ prismId: ID, version: 2 }, { prismId: ID, version: 2 })).toBe(true);
    expect(
      acceptFrameMessage(
        { prismId: ID, version: 2, buildGen: 0 },
        { prismId: ID, version: 2, buildGen: 1 },
      ),
    ).toBe(false);
    expect(
      acceptFrameMessage(
        { prismId: ID, version: 2, buildGen: 1 },
        { prismId: ID, version: 2, buildGen: 1 },
      ),
    ).toBe(true);
    const prevGood = { prismId: ID, version: 1, buildGen: 0, html: "<h1>Good</h1>" };
    const diag = { prismId: ID, version: 2, buildGen: 0, html: "<h1>Build error</h1>" };
    expect(nextLastGood(prevGood, diag, false)).toBe(prevGood);
    expect(nextLastGood(null, diag, false)).toBeNull();
    expect(nextLastGood(prevGood, diag, true)).toBe(diag);

    // Failed build returns built:false and is not cached, so reloading fetches the recovered build.
    const pid = "0193b5c2-0000-7000-8000-0000000000f1";
    forgetRenderedHtml(pid, 1);
    let calls = 0;
    const { api } = mockApi(() => {
      calls += 1;
      return calls === 1
        ? new Response("<h1>Diagnostic</h1>", {
            headers: { "Content-Type": "text/html", "x-prism-build-status": "failed" },
          })
        : new Response("<h1>Built</h1>", { headers: { "Content-Type": "text/html" } });
    });
    expect(await loadRenderedPage(api, pid, 1)).toEqual({
      html: "<h1>Diagnostic</h1>",
      built: false,
    });
    expect(await loadRenderedPage(api, pid, 1)).toEqual({ html: "<h1>Built</h1>", built: true });
    forgetRenderedHtml(pid, 1);
  });

  test("exportDeckHtml downloads built HTML and refuses failed builds with a notice", async () => {
    const downloads: { name: string; content: string }[] = [];
    const okApi = mockApi(
      () =>
        new Response("<!doctype html><p>Deck</p>", { headers: { "Content-Type": "text/html" } }),
    ).api;
    expect(
      await exportDeckHtml(okApi, ID, 2, "Q3 Deck", (name, content) =>
        downloads.push({ name, content }),
      ),
    ).toBeNull();
    expect(downloads).toEqual([{ name: "q3-deck-v2.html", content: "<!doctype html><p>Deck</p>" }]);

    const badApi = mockApi(
      () =>
        new Response("<h1>Build failed</h1>", {
          headers: { "Content-Type": "text/html", "x-prism-build-status": "failed" },
        }),
    ).api;
    const notice = await exportDeckHtml(badApi, ID, 2, "Q3 Deck", (name, content) =>
      downloads.push({ name, content }),
    );
    expect(notice).toContain("v2 doesn't build");
    expect(downloads).toHaveLength(1);
  });

  test("seenMatchesArtifact rejects mismatched kind, tag identity, or fence-vs-tag registry hits", () => {
    const htmlArt = { kind: "html" as const, slug: "dash", origin: "tag" as const };
    expect(seenMatchesArtifact({ kind: "html", slug: "dash" }, htmlArt)).toBe(true);
    expect(seenMatchesArtifact({ kind: "svg", slug: "dash" }, htmlArt)).toBe(false);
    expect(seenMatchesArtifact({ kind: "html", slug: "other" }, htmlArt)).toBe(false);
    expect(seenMatchesArtifact({ kind: "html", slug: "prism:p1" }, htmlArt)).toBe(true);
    const fenceArt = {
      kind: "html" as const,
      slug: "fence-html-1",
      origin: "fence" as const,
      body: "<h1>Fence A</h1>",
    };
    expect(seenMatchesArtifact({ kind: "html", slug: "dash" }, fenceArt)).toBe(false);
    expect(seenMatchesArtifact({ kind: "html", slug: "fence-html-1" }, fenceArt)).toBe(true);
    expect(
      seenMatchesArtifact({ kind: "html", slug: "fence-html-1" }, fenceArt, { verifyFence: true }),
    ).toBe(false);
    expect(
      seenMatchesArtifact(
        { kind: "html", slug: "fence-html-1", body: "<h1>Fence B</h1>" },
        fenceArt,
      ),
    ).toBe(false);
    expect(
      seenMatchesArtifact(
        { kind: "html", slug: "fence-html-1", body: "<h1>Fence A</h1>" },
        fenceArt,
        { verifyFence: true },
      ),
    ).toBe(true);
  });

  test("revisiting a failed v1 assigns a fresh buildGen and rejects stale generation bridge errors", () => {
    const start = { prismId: ID, version: 1, reloadToken: 0, buildGen: 0 };
    const failedV1 = {
      prismId: ID,
      version: 1,
      buildGen: start.buildGen,
      html: "<h1>Diagnostic</h1>",
      built: false,
    };
    expect(resolveCurrentDoc(failedV1, null, { prismId: ID, version: 1, buildGen: 0 })).toBe(
      failedV1,
    );
    // Switch to uncached v2, then return to v1 before v2 resolves.
    const onV2 = nextFetchGen(start, ID, 2, 0);
    expect(onV2.buildGen).toBe(1);
    const backToV1 = nextFetchGen(onV2, ID, 1, 0);
    expect(backToV1.buildGen).toBe(2);
    // Old failed v1 diagnostic must NOT mount as current for the new v1 fetch generation.
    expect(
      resolveCurrentDoc(failedV1, null, { prismId: ID, version: 1, buildGen: backToV1.buildGen }),
    ).toBeNull();
    // Bridge errors from the previous failed buildGen (0) are rejected under the fresh gen (2).
    expect(
      acceptFrameMessage(
        { prismId: ID, version: 1, buildGen: failedV1.buildGen },
        { prismId: ID, version: 1, buildGen: backToV1.buildGen },
      ),
    ).toBe(false);
    expect(
      acceptFrameMessage(
        { prismId: ID, version: 1, buildGen: backToV1.buildGen },
        { prismId: ID, version: 1, buildGen: backToV1.buildGen },
      ),
    ).toBe(true);
  });

  test("Quick Edit rejects conflicting language even when title contains a quoted >", () => {
    const attrReply =
      '<rantai-artifact title="A > B" kind="code" language="typescript">const x = 1;</rantai-artifact>';
    expect(extractSource("code", attrReply, "javascript")).toBeNull();
    const fenceReply =
      '<rantai-artifact title="A > B" kind="code">\n```typescript\nconst x: number = 1;\n```\n</rantai-artifact>';
    expect(extractSource("code", fenceReply, "javascript")).toBeNull();
    const matching =
      '<rantai-artifact title="A > B" kind="code" language="javascript">const x = 1;</rantai-artifact>';
    expect(extractSource("code", matching, "javascript")).toBe("const x = 1;");
    const withInlineExample = [
      'Example: `<rantai-artifact kind="code">`',
      '<rantai-artifact title="A > B" kind="code">',
      "```typescript",
      "const x: number = 1;",
      "```",
      "</rantai-artifact>",
    ].join("\n");
    expect(extractSource("code", withInlineExample, "javascript")).toBeNull();
    const withInlineExampleJs = [
      'Example: `<rantai-artifact kind="code" language="python">`',
      '<rantai-artifact title="A > B" kind="code">',
      "```javascript",
      "const x = 1;",
      "```",
      "</rantai-artifact>",
    ].join("\n");
    expect(extractSource("code", withInlineExampleJs, "javascript")).toBe("const x = 1;");
  });
});
