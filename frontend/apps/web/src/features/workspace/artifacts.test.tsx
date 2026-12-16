import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import shared from "../../../../../../tests/fixtures/artifact-tags.json";
import { DEFAULT_PREFERENCES, applyPreferences } from "../settings/preferences";
import { ArtifactCard, IDLE_CARD } from "./ArtifactCard";
import { ChatThreadView } from "./ChatThreadView";
import {
  intervalVisits,
  protectedContains,
  protectedCoverage,
  resetIntervalVisits,
} from "./artifactProtected";
import { findTagSpans, partialSuffix, unfinishedTag } from "./artifactTags";
import {
  type ParsedArtifact,
  artifactSubtitle,
  artifactsIn,
  fenceArtifactKind,
  inferLanguage,
  proseOf,
  splitArtifacts,
  unwrapFence,
} from "./artifacts";
import { type ChatThread, emptyThread } from "./chatThread";
import { completedArtifacts, streamingArtifact } from "./useChatArtifacts";

const APP = "export default function App() {\n  return <button onClick={() => 1}>Hi</button>;\n}";
const TAGGED = `Here is the counter.\n\n<rantai-artifact id="counter-app" kind="react" title="Counter">\n${APP}\n</rantai-artifact>\n\nClick it!`;

type QuotedCase = { content: string; quotedRanges?: number[][] };
const RAW_TAG_FRAGMENT = /<rantai-a/gi;

function unexpectedRawTags(prose: string, c: QuotedCase, prefixLength: number): number {
  const shown = [...prose.matchAll(RAW_TAG_FRAGMENT)].length;
  if (!shown || !c.quotedRanges) return shown;
  const prefix = c.content.slice(0, prefixLength);
  const visible = prefix.slice(0, prefix.length - unfinishedTag(prefix));
  const tags = findTagSpans(visible);
  let allowed = 0;
  for (const match of visible.matchAll(RAW_TAG_FRAGMENT)) {
    const pos = match.index;
    if (tags.some(({ start, end }) => start <= pos && pos < end)) continue;
    if (c.quotedRanges.some(([a = 0, b = 0]) => a <= pos && pos + match[0].length <= b)) {
      allowed++;
    }
  }
  return Math.max(0, shown - allowed);
}

describe("rantai-artifact parsing", () => {
  test("a completed block becomes one artifact between two Markdown runs", () => {
    const parts = splitArtifacts(TAGGED);
    expect(parts.map((p) => p.type)).toEqual(["markdown", "artifact", "markdown"]);
    const art = parts[1]?.type === "artifact" ? parts[1].artifact : null;
    expect(art).toEqual({
      slug: "counter-app",
      kind: "react",
      title: "Counter",
      body: APP,
      streaming: false,
      origin: "tag",
      language: null,
    });
    expect(proseOf(parts)).not.toContain("rantai-artifact");
    expect(proseOf(parts)).toContain("Click it!");
  });

  test("attributes parse in any order, with single quotes and entities", () => {
    const [a] = artifactsIn(
      "<rantai-artifact title='Q3 &amp; Q4' kind=\"MERMAID\" id='Flow Chart!'>flowchart LR\n A-->B</rantai-artifact>",
    );
    expect(a?.kind).toBe("mermaid");
    expect(a?.title).toBe("Q3 & Q4");
    expect(a?.slug).toBe("flow-chart");
  });

  test("an unclosed block streams, and its partial closing tag never shows", () => {
    const live = `Working on it\n<rantai-artifact id="a" kind="html" title="Page">\n<h1>Hel</rantai-arti`;
    const [a] = artifactsIn(live, { live: true });
    expect(a?.streaming).toBe(true);
    expect(a?.body).toBe("<h1>Hel");
    const parts = splitArtifacts(live, { live: true });
    expect(proseOf(parts)).toBe("Working on it\n\n");
  });

  test("a half-typed opening tag is hidden while live, not rendered as text", () => {
    expect(proseOf(splitArtifacts("Sure. <rantai-arti", { live: true }))).toBe("Sure. ");
    const partial = splitArtifacts('Sure. <rantai-artifact id="d" kind="deck', { live: true });
    expect(partial[1]?.type === "artifact" && partial[1].artifact.streaming).toBe(true);
    expect(partial[1]?.type === "artifact" && partial[1].artifact.slug).toBe("d");
  });

  test("several artifacts in one answer keep their order and ordinals", () => {
    const md = [
      "Two things:",
      '<rantai-artifact id="chart" kind="svg" title="Chart"><svg></svg></rantai-artifact>',
      "and",
      '<rantai-artifact id="script" kind="python" title="Plot">print(1)</rantai-artifact>',
    ].join("\n");
    const parts = splitArtifacts(md);
    const arts = parts.flatMap((p) => (p.type === "artifact" ? [p] : []));
    expect(arts.map((p) => [p.ordinal, p.artifact.slug, p.artifact.kind])).toEqual([
      [0, "chart", "svg"],
      [1, "script", "code"],
    ]);
    expect(arts[1]?.artifact.language).toBe("python");
  });

  test("a fenced body inside the tag is unwrapped and its language kept", () => {
    const [a] = artifactsIn(
      '<rantai-artifact id="calc" kind="code" title="Calc">\n```typescript\nconst x: number = 1;\n```\n</rantai-artifact>',
    );
    expect(a?.body).toBe("const x: number = 1;");
    expect(a?.language).toBe("typescript");
    // An opening fence that never closes is source, as on the server.
    expect(unwrapFence("\n```py\nprint(1)\n")).toBe("```py\nprint(1)");
  });

  test("an empty tag shows no card but keeps its place in the count", () => {
    const md =
      '<rantai-artifact id="e" kind="html" title="E">  \n</rantai-artifact>\n<rantai-artifact kind="html" title="R"><p>r</p></rantai-artifact>';
    const parts = splitArtifacts(md);
    const cards = parts.flatMap((p) => (p.type === "artifact" ? [p] : []));
    expect(cards.map((c) => [c.ordinal, c.artifact.slug])).toEqual([[1, "html-2"]]);
  });

  test("missing id and title fall back to stable defaults", () => {
    const [a] = artifactsIn('<rantai-artifact kind="deck">{"title":"x"}</rantai-artifact>');
    expect(a?.slug).toBe("deck-1");
    expect(a?.title).toBe("Slide Deck");
  });

  test("language inference and subtitles", () => {
    expect(inferLanguage("import numpy as np\nprint(np.pi)")).toBe("python");
    expect(inferLanguage("const a = 1;\nconsole.log(a)")).toBe("javascript");
    expect(inferLanguage("interface A { b: string }")).toBe("typescript");
    expect(artifactSubtitle("react", null)).toBe("Interactive React App");
    expect(artifactSubtitle("mermaid", null)).toBe("Mermaid Diagram");
    expect(artifactSubtitle("code", "python")).toBe("Python · Runnable");
    expect(artifactSubtitle("deck", null)).toBe("Slide Deck");
  });
});

describe("the cases shared with the server", () => {
  for (const c of shared.cases) {
    test(c.name, () => {
      expect(artifactsIn(c.content, { fences: false })).toEqual(
        c.artifacts.map(
          (a) => ({ ...a, streaming: false, origin: "tag" }) as unknown as ParsedArtifact,
        ),
      );
    });
  }

  test("no prefix of a live answer shows a raw tag outside a declared example", () => {
    for (const c of shared.cases.filter((x) => x.artifacts.length > 0)) {
      for (let n = 0; n <= c.content.length; n++) {
        const parts = splitArtifacts(c.content.slice(0, n), { live: true, fences: false });
        const prose = proseOf(parts);
        expect(unexpectedRawTags(prose, c, n), `${c.name} prefix ${n}`).toBe(0);
      }
    }
  });

  test("recovery with many protected literal closes is linear", () => {
    const visited: number[] = [];
    for (const n of [200, 400]) {
      const lines = Array.from({ length: n }, () => 's="</rantai-artifact>";');
      const content = `<rantai-artifact kind=js>${lines.map((line) => `${line}\n`).join("")}`;
      resetIntervalVisits();
      const arts = artifactsIn(content, { fences: false });
      const visits = intervalVisits();
      expect(arts).toHaveLength(1);
      expect(arts[0]?.incomplete).toBe(true);
      expect(arts[0]?.body).toBe(lines.join("\n"));
      expect(visits).toBeGreaterThanOrEqual(n);
      expect(visits).toBeLessThanOrEqual(4 * content.length);
      visited.push(visits);
    }
    expect(visited[1] ?? 0).toBeLessThanOrEqual(3 * (visited[0] ?? 1) + 8);
  });

  test("protected coverage handles nested, overlapping and out-of-order spans", () => {
    const spans: Array<[number, number]> = [
      [8, 12],
      [2, 15],
      [6, 10],
      [4, 5],
    ];
    resetIntervalVisits();
    const cover = protectedCoverage(20, spans);
    for (let position = 0; position < 20; position++) {
      const expected = spans.some(([start, end]) => position >= start && position < end);
      expect(protectedContains(cover, position)).toBe(expected);
    }
  });

  test("the prefix guard rejects a second identical opener outside the declared example", () => {
    const c: QuotedCase | undefined = shared.cases.find((x) => x.name === "spec probe 25");
    if (!c) throw new Error("Missing repeated SVG example");
    expect(c.quotedRanges).toEqual([[77, 127]]);
    const prose = proseOf(splitArtifacts(c.content, { fences: false }));
    expect(unexpectedRawTags(prose, c, c.content.length)).toBe(0);
    const leaked = `${prose}<rantai-artifact kind=svg>`;
    expect(unexpectedRawTags(leaked, c, c.content.length)).toBe(1);
    // The same count at the wrong source position must also fail.
    const swapped = { ...c, quotedRanges: [[130, 180]] };
    expect(unexpectedRawTags(prose, swapped, c.content.length)).toBe(1);
  });

  const liveCards = (content: string, n: number) =>
    artifactsIn(content.slice(0, n), { live: true, fences: false });
  const sharedCase = (name: string) => {
    const c = shared.cases.find((x) => x.name === name);
    if (!c) throw new Error(`Missing case ${name}`);
    return c.content;
  };

  test("a code span still open in a live answer holds the example after it", () => {
    const content = sharedCase("spec probe 25");
    const genuine = content.lastIndexOf("<rantai-artifact");
    const example = content.indexOf("Use ");
    for (let n = 0; n <= genuine; n++) {
      const cards = liveCards(content, n);
      expect(cards.length, `prefix ${n}`).toBeLessThanOrEqual(1);
      if (n >= example) {
        expect(cards[0]?.language).toBe("python");
        expect(streamingArtifact(content.slice(0, n))).toBeNull();
      }
    }
    // The genuine SVG after the example streams before its close arrives.
    expect(streamingArtifact(content.slice(0, -1))?.kind).toBe("svg");
    const streaming = liveCards(content, content.length - 1);
    expect(streaming.map((a) => [a.kind, a.streaming])).toEqual([
      ["code", false],
      ["svg", true],
    ]);
  });

  test("a span that cannot close any more no longer holds a genuine card", () => {
    const tag = "<rantai-artifact kind=svg><svg/>";
    const held = `Use \`x\n${tag}`;
    expect(liveCards(held, held.length)).toEqual([]);
    expect(proseOf(splitArtifacts(held, { live: true }))).toBe("Use `x\n");
    for (const content of [`Use \`x\` here\n${tag}`, `Use \`x\n\n${tag}`]) {
      expect(liveCards(content, content.length).map((a) => a.kind)).toEqual(["svg"]);
    }
    // The finished answer is not held: the run was literal after all.
    expect(artifactsIn(held, { fences: false }).map((a) => a.kind)).toEqual(["svg"]);
  });

  test("a JS template still open in a live answer keeps its source in the code card", () => {
    const content = sharedCase("review probe 147");
    const declaration = content.indexOf("const tag");
    for (let n = 0; n <= content.length; n++) {
      const cards = liveCards(content, n);
      expect(cards.length, `prefix ${n}`).toBeLessThanOrEqual(1);
      if (n >= declaration + "const t".length && n < content.length) {
        // Everything that arrived, apart from a half-typed tag, is source in the open card.
        const sent = content.slice(declaration, n);
        const typing = Math.max(partialSuffix(sent, "</rantai-artifact>"), unfinishedTag(sent));
        const source = sent.slice(0, sent.length - typing);
        expect(streamingArtifact(content.slice(0, n))?.kind).toBe("code");
        expect(cards[0]?.streaming, `prefix ${n}`).toBe(true);
        expect(cards[0]?.body, `prefix ${n}`).toEndWith(source.trimEnd());
      }
    }
  });

  test("a soft break before the closing backtick does not release a quoted card", () => {
    const prefix = "Use `example:\n<rantai-artifact kind=svg><svg/></rantai-artifact>\n";
    for (const tail of ["", " ", "  ", "  `"]) {
      expect(liveCards(prefix + tail, prefix.length + tail.length)).toEqual([]);
    }
    const paragraph = `${prefix}\n`;
    expect(liveCards(paragraph, paragraph.length).map((a) => a.kind)).toEqual(["svg"]);
  });

  test("a quoted example in continuing source never opens a second live card", () => {
    for (const name of ["spec probe 62", "spec probe 78", "spec probe 94", "spec probe 102"]) {
      const content = sharedCase(name);
      for (let n = content.indexOf("<rantai-artifact", 1); n <= content.length; n++) {
        expect(liveCards(content, n), `${name} prefix ${n}`).toHaveLength(1);
      }
    }
  });

  test("an unfinished comment without an example still recovers the real close", () => {
    const content = sharedCase("spec probe 98");
    expect(liveCards(content, content.length)).toEqual(artifactsIn(content));
  });

  test("a source-like phrase in prose does not reopen a completed code card", () => {
    for (const kind of ["js", "python", "code"]) {
      const body = kind === "python" ? "# done" : "// done";
      const tag = `<rantai-artifact kind=${kind}>${body}</rantai-artifact>`;
      for (const prose of ["Note (optional)", "Example.com is the host.", "print(1)"]) {
        const text = `${tag}\n${prose}`;
        expect(liveCards(text, text.length)).toEqual(artifactsIn(tag));
      }
    }
  });

  test("prose after a genuine comment close leaves the card complete", () => {
    const content = "<rantai-artifact kind=js>// done</rantai-artifact>\nThat prints nothing.";
    const after = content.indexOf("\n");
    for (let n = after; n <= content.length; n++) {
      const cards = liveCards(content, n);
      expect(
        cards.map((a) => [a.body, a.streaming]),
        `prefix ${n}`,
      ).toEqual([["// done", false]]);
    }
  });

  for (const c of shared.fence_cases) {
    test(`fence: ${c.name}`, () => {
      const parts = splitArtifacts(c.content);
      const got: Array<{
        kind: string;
        language: string | null;
        ordinal: number;
        title?: string;
      }> = parts.flatMap((p) => {
        if (p.type !== "artifact") return [];
        const expected = c.artifacts[p.ordinal];
        return [
          {
            kind: p.artifact.kind,
            language: p.artifact.language,
            ordinal: p.ordinal,
            ...(expected && "title" in expected ? { title: p.artifact.title } : {}),
          },
        ];
      });
      expect(got).toEqual([...c.artifacts]);
    });
  }
});

describe("raw fence fallback", () => {
  const py = Array.from({ length: 15 }, (_, i) => `x${i} = ${i}`).join("\n");

  test("substantial fences become artifacts; snippets stay code blocks", () => {
    expect(fenceArtifactKind("mermaid", "flowchart LR\n A-->B")?.kind).toBe("mermaid");
    expect(fenceArtifactKind("svg", "<svg/>")?.kind).toBe("svg");
    expect(fenceArtifactKind("xml", "<svg viewBox='0 0 1 1'></svg>")?.kind).toBe("svg");
    expect(fenceArtifactKind("html", "<!doctype html><html></html>")?.kind).toBe("html");
    expect(fenceArtifactKind("html", "<b>bold</b>")).toBeNull();
    expect(fenceArtifactKind("tsx", APP)?.kind).toBe("react");
    expect(fenceArtifactKind("tsx", "const a = <b/>;")).toBeNull();
    expect(fenceArtifactKind("python", py)).toEqual({ kind: "code", language: "python" });
    expect(fenceArtifactKind("python", "import numpy as np")).toBeNull();
    expect(fenceArtifactKind("python", "plt.plot([1])\nplt.savefig('a.png')")?.kind).toBe("code");
    const js = Array.from({ length: 15 }, (_, i) => `console.log(${i});`).join("\n");
    expect(fenceArtifactKind("js", js)).toEqual({ kind: "code", language: "javascript" });
    expect(fenceArtifactKind("js", `${js}\ndocument.title = "x";`)).toBeNull();
    expect(fenceArtifactKind("tsx", "function App() { return <b/> }")).toBeNull();
    expect(fenceArtifactKind("python", "print(1)")).toBeNull();
    expect(fenceArtifactKind("ts", "const a = 1")).toBeNull();
    expect(fenceArtifactKind("json", '{"title":"Deck","slides":[{"heading":"Intro"}]}')).toEqual({
      kind: "deck",
      language: null,
    });
    expect(fenceArtifactKind("json", '{"title":"Deck","slides":[[]]}')).toBeNull();
  });

  test("a document, a short script that shows output, and file-writing JS are cards", () => {
    const doc = ["# Launch plan", "", ...Array.from({ length: 14 }, (_, i) => `- step ${i}`)];
    expect(fenceArtifactKind("markdown", doc.join("\n"))?.kind).toBe("markdown");
    expect(fenceArtifactKind("md", doc.slice(1).join("\n"))).toBeNull();
    expect(fenceArtifactKind("md", "# Title\n\nshort")).toBeNull();
    const shortPy =
      "nums = [3, 1, 2]\nnums.sort()\ntotal = sum(nums)\nmean = total / 3\nprint(mean)";
    expect(fenceArtifactKind("python", shortPy)).toEqual({ kind: "code", language: "python" });
    expect(fenceArtifactKind("python", shortPy.replace("print(mean)", "mean"))).toBeNull();
    const fileJs = [
      'const fs = require("fs");',
      "const rows = [1, 2, 3];",
      'const csv = rows.join("\\n");',
      "const out = `${csv}\\n`;",
      'fs.writeFileSync("out.csv", out);',
    ].join("\n");
    expect(fenceArtifactKind("js", fileJs)).toEqual({ kind: "code", language: "javascript" });
    const md = ["```markdown", ...doc, "```"].join("\n");
    expect(artifactsIn(md)[0]?.title).toBe("Launch plan");
  });

  test("a qualifying fence splits the answer; others stay in the Markdown", () => {
    const md =
      "Diagram:\n\n```mermaid\nflowchart LR\n  A-->B\n```\n\nSnippet:\n\n```ts\nconst a = 1;\n```";
    const parts = splitArtifacts(md);
    expect(parts.map((p) => p.type)).toEqual(["markdown", "artifact", "markdown"]);
    const art = parts[1]?.type === "artifact" ? parts[1].artifact : null;
    expect(art?.origin).toBe("fence");
    expect(art?.slug).toBe("fence-mermaid-1");
    expect(art?.body).toBe("flowchart LR\n  A-->B");
    expect(parts[2]?.type === "markdown" && parts[2].text).toContain("```ts");
  });

  test("fences are ignored when the answer already uses tags", () => {
    const md = `${TAGGED}\n\n\`\`\`mermaid\nflowchart LR\n A-->B\n\`\`\``;
    expect(artifactsIn(md).map((a) => a.origin)).toEqual(["tag"]);
  });

  test("an unclosed qualifying fence streams only while live", () => {
    const md = "```mermaid\nflowchart LR\n  A-->";
    expect(artifactsIn(md, { live: true })[0]?.streaming).toBe(true);
    expect(artifactsIn(md)).toEqual([]);
  });
});

describe("chat lifecycle helpers", () => {
  test("only finished, non-empty tag artifacts are saved; fences wait for a click", () => {
    const md = `${TAGGED}\n<rantai-artifact id="empty" kind="html"></rantai-artifact>`;
    expect(completedArtifacts("m1", md).map((p) => [p.ordinal, p.artifact.slug])).toEqual([
      [0, "counter-app"],
    ]);
    expect(completedArtifacts("m1", "```mermaid\nflowchart LR\n A-->B\n```")).toEqual([]);
  });

  test("the artifact being written is the trailing unclosed one", () => {
    expect(streamingArtifact(`${TAGGED} and <rantai-artifact id="b" kind="svg">`)?.slug).toBe("b");
    expect(streamingArtifact(TAGGED)).toBeNull();
  });
});

describe("inline artifact cards", () => {
  function thread(content: string, status: "streaming" | "done"): ChatThread {
    return {
      ...emptyThread(),
      chatId: "c1",
      streaming: status === "streaming",
      messages: [
        { id: "u1", role: "user", content: "Build a counter", status: "done" },
        { id: "a1", role: "assistant", content, status },
      ],
    };
  }

  test("a finished answer shows a card with title, subtitle and saved version pill", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView
        thread={thread(TAGGED, "done")}
        artifacts={{
          stateFor: () => ({ version: 2, saving: false, failed: false, active: true }),
          onOpen: () => undefined,
        }}
      />,
    );
    expect(html).toContain('class="art-card is-active"');
    expect(html).toContain(">Counter</span>");
    expect(html).toContain("Interactive React App");
    expect(html).toContain(">v2</span>");
    expect(html).toContain("Click it!");
    expect(html).not.toContain("rantai-artifact");
    expect(html).not.toContain("export default function App");
  });

  test("a streaming artifact pulses and never leaks its raw tag", () => {
    const live = 'Building…\n<rantai-artifact id="x" kind="mermaid" title="Flow">\nflowchart';
    const html = renderToStaticMarkup(<ChatThreadView thread={thread(live, "streaming")} />);
    expect(html).toContain("is-streaming");
    expect(html).toContain("Writing…");
    expect(html).toContain("Mermaid Diagram");
    expect(html).not.toContain("&lt;rantai-artifact");
  });

  test("with Prisms off a code block stays a code block; a Prism that was asked for stays", () => {
    const fence = "See:\n\n```mermaid\nflowchart LR\n  A-->B\n```\n";
    const render = (md: string) =>
      renderToStaticMarkup(<ChatThreadView thread={thread(md, "done")} />);
    expect(render(fence)).toContain("art-card");
    applyPreferences({ ...DEFAULT_PREFERENCES, prisms: false });
    try {
      expect(render(fence)).not.toContain("art-card");
      expect(render(TAGGED)).toContain("art-card");
    } finally {
      applyPreferences(DEFAULT_PREFERENCES);
    }
  });

  test("the canvas replaces the citation viewer in the split", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView thread={thread(TAGGED, "done")} canvas={<aside className="pc-pane" />} />,
    );
    expect(html).toContain("thread-split--canvas");
    expect(html).toContain('<aside class="pc-pane"></aside>');
  });

  test("without an opener (Incognito) the card offers its source instead", () => {
    const [art] = artifactsIn(TAGGED);
    if (!art) throw new Error("no artifact");
    const html = renderToStaticMarkup(<ArtifactCard artifact={art} />);
    expect(html).toContain("Show source");
    expect(html).toContain("Not saved");
  });
});

describe("cards for answers that went wrong", () => {
  const [art] = artifactsIn('<rantai-artifact id="x" kind="html" title="P"><h1>Hel');
  const card = (state = IDLE_CARD) =>
    art
      ? renderToStaticMarkup(
          <ArtifactCard
            artifact={state.conflict ? { ...art, incomplete: undefined as never } : art}
            state={state}
            onOpen={() => undefined}
            onReplaceNewer={() => undefined}
          />,
        )
      : "";

  test("a cut-off document says so instead of writing forever, and is not saved", () => {
    expect(card()).toContain("Cut off");
    expect(card()).not.toContain("Writing…");
    expect(completedArtifacts("m1", '<rantai-artifact id="x" kind="html"><h1>Hel')).toEqual([]);
  });

  test("a conflict offers the choice", () => {
    const html = card({ ...IDLE_CARD, conflict: true });
    expect(html).toContain("This Prism was edited after this answer");
    expect(html).toContain("Save this one on top");
  });

  test("a recorded conflict names the version a replace overwrites", () => {
    const html = card({ ...IDLE_CARD, conflict: true, newerVersion: 4 });
    expect(html).toContain("v4 was saved after this answer started.");
    expect(html).toContain("Replace v4");
  });
});

describe("an artifact in an answer that hit its length limit", () => {
  const [art] = artifactsIn(
    '<rantai-artifact id="x" kind="html" title="P"><h1>Hi</h1></rantai-artifact>',
  );
  test("is not saved until the person keeps it", () => {
    if (!art) throw new Error("no artifact");
    const html = renderToStaticMarkup(
      <ArtifactCard
        artifact={art}
        state={{ ...IDLE_CARD, unsaved: "cut-off" }}
        onOpen={() => undefined}
        onKeepIncomplete={() => undefined}
      />,
    );
    expect(html).toContain("Not saved");
    expect(html).toContain("hit its length limit");
    expect(html).toContain("Save anyway");
  });

  test("an artifact holding a hidden-data placeholder says why it can't be saved", () => {
    if (!art) throw new Error("no artifact");
    const html = renderToStaticMarkup(
      <ArtifactCard
        artifact={art}
        state={{ ...IDLE_CARD, unsaved: "placeholder" }}
        onOpen={() => undefined}
      />,
    );
    expect(html).toContain("Not saved");
    expect(html).toContain("placeholder for hidden personal data");
  });

  test("a draft says why it was not saved and offers no save", () => {
    if (!art) throw new Error("no artifact");
    const html = renderToStaticMarkup(
      <ArtifactCard
        artifact={art}
        state={{ ...IDLE_CARD, unsaved: "draft" }}
        onOpen={() => undefined}
        onKeepIncomplete={() => undefined}
      />,
    );
    expect(html).toContain(">Draft<");
    expect(html).toContain("before a tool step");
    expect(html).not.toContain("Save anyway");
  });
});
