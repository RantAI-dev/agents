import { describe, expect, test } from "bun:test";
import type { ChatCitationDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { ChatThreadView } from "../workspace/ChatThreadView";
import { type ChatThread, emptyThread } from "../workspace/chatThread";
import { CitationViewer } from "./CitationViewer";
import { CitedText, SourcesCard } from "./CitedAnswer";
import { matchesInDocument, orderedSources, parseCitedText, stepSource } from "./citations";

function cite(index: number, over: Partial<ChatCitationDto> = {}): ChatCitationDto {
  return {
    index,
    docId: `0193b5c2-0000-7000-8000-00000000d00${index}`,
    kbId: "0193b5c2-0000-7000-8000-00000000a001",
    title: `Policy ${index}`,
    filename: `policy-${index}.pdf`,
    page: index * 10,
    score: 0.5,
    snippet: `Passage number ${index}.`,
    ...over,
  };
}

const CITES = [cite(1), cite(2), cite(3)];
const ANSWER = "Standard terms are 30 days [1]. Government buyers may get 90 [2].";
const noop = () => undefined;

function threadWith(content: string, citations: readonly ChatCitationDto[]): ChatThread {
  return {
    ...emptyThread(),
    messages: [
      { id: "u1", role: "user", content: "Is 90 days standard? [1]", status: "done" },
      { id: "a1", role: "assistant", content, status: "done", citations },
    ],
  };
}

describe("inline citation markers", () => {
  test("[N] markers resolve to known citations; unknown ones stay text", () => {
    const segs = parseCitedText("A [1] b [9] c [2]", CITES);
    expect(segs.map((s) => (s.kind === "cite" ? `#${s.citation.index}` : s.text))).toEqual([
      "A ",
      "#1",
      " b [9] c ",
      "#2",
    ]);
    expect(parseCitedText("plain [1]", [])).toEqual([{ kind: "text", text: "plain [1]" }]);
  });

  test("assistant messages render blue pills; user text and uncited answers do not", () => {
    const html = renderToStaticMarkup(<ChatThreadView thread={threadWith(ANSWER, CITES)} />);
    expect(html.match(/class="cite-pill"/g)).toHaveLength(2);
    expect(html).toContain('aria-label="Source 1: Policy 1, page 10"');
    expect(html).toContain("Is 90 days standard? [1]");
    expect(html).toContain('aria-label="Sources"');
    // Popovers stay closed until hovered, focused or clicked.
    expect(html).not.toContain("cite-pop");

    const plain = renderToStaticMarkup(
      <ChatThreadView thread={threadWith("No sources [1].", [])} />,
    );
    expect(plain).not.toContain("cite-pill");
    expect(plain).toContain("No sources [1].");
  });

  test("an open pill shows the popover with title, page, quote and Open source", () => {
    const html = renderToStaticMarkup(
      <CitedText
        text={ANSWER}
        citations={CITES}
        activeSource={null}
        onOpenSource={noop}
        defaultOpenCite={2}
      />,
    );
    expect(html).toContain('aria-expanded="true"');
    expect(html.match(/aria-expanded="true"/g)).toHaveLength(1);
    expect(html.match(/class="cite-pop"/g)).toHaveLength(1);
    expect(html).toContain("Policy 2");
    expect(html).toContain("p.20");
    expect(html).toContain("Passage number 2.");
    expect(html).toContain("Open source");
    expect(html).not.toContain("Passage number 1.");
  });
});

describe("sources card", () => {
  test("lists cited sources, marks the active one, and folds unused ones", () => {
    const html = renderToStaticMarkup(
      <SourcesCard text={ANSWER} citations={CITES} activeSource={2} onOpenSource={noop} />,
    );
    expect(html).toContain("Policy 1");
    expect(html).toContain("Policy 2");
    expect(html).not.toContain("Policy 3");
    expect(html).toContain("1 more was searched but not used");
    expect(html.match(/aria-current="true"/g)).toHaveLength(1);
    expect(html).toMatch(/aria-current="true"[^>]*><span class="src__n">2</);
  });

  test("dedupes repeated indices and keeps citation order", () => {
    expect(orderedSources([cite(2), cite(1), cite(2)]).map((c) => c.index)).toEqual([1, 2]);
  });
});

describe("source viewer", () => {
  test("shows title, filename, page badge, match pill and the quoted passage", () => {
    const html = renderToStaticMarkup(
      <CitationViewer citations={CITES} activeIndex={2} onSelect={noop} onClose={noop} />,
    );
    expect(html).toContain('aria-label="Source viewer"');
    expect(html).toContain("Policy 2");
    expect(html).toContain("policy-2.pdf");
    expect(html).toContain("Page 20");
    expect(html).toContain("1 match");
    expect(html).toContain('data-cite="2"');
    expect(html).toContain("Passage number 2.");
    expect(html).toContain("Source 2 of 3");
    expect(html).toContain('aria-label="Close source viewer"');
  });

  test("switching sources moves through the list and clamps at the ends", () => {
    expect(stepSource(CITES, 2, 1)).toBe(3);
    expect(stepSource(CITES, 2, -1)).toBe(1);
    expect(stepSource(CITES, 3, 1)).toBe(3);
    expect(stepSource(CITES, 1, -1)).toBe(1);
    const first = renderToStaticMarkup(
      <CitationViewer citations={CITES} activeIndex={1} onSelect={noop} onClose={noop} />,
    );
    const last = renderToStaticMarkup(
      <CitationViewer citations={CITES} activeIndex={3} onSelect={noop} onClose={noop} />,
    );
    expect(first).toContain("Passage number 1.");
    expect(first).toMatch(/<button[^>]*disabled=""[^>]*>.*Prev/);
    expect(last).toContain("Passage number 3.");
    expect(last).toContain("Source 3 of 3");
  });

  test("the match pill counts passages from the same document", () => {
    const sameDoc = [cite(1), cite(2, { docId: cite(1).docId })];
    expect(matchesInDocument(sameDoc, cite(1))).toBe(2);
  });
});
