import { describe, expect, test } from "bun:test";
import type { ChatCitationDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { ChatThreadView } from "../workspace/ChatThreadView";
import { type ChatThread, emptyThread } from "../workspace/chatThread";
import { CitationViewer, DocumentPages } from "./CitationViewer";
import { CitedText, SourcesCard } from "./CitedAnswer";
import {
  clampPage,
  documentText,
  highlightPassage,
  isWithheld,
  matchesInDocument,
  orderedSources,
  parseCitedText,
  stepSource,
  textFilename,
  withhold,
} from "./citations";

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

describe("a source the reader may no longer open", () => {
  const gone = cite(2, { title: "", filename: "", snippet: "", score: 0, available: false });
  const sources = [cite(1), gone];

  test("a refusal empties every citation of that document and no other", () => {
    const list = [cite(1, { docId: "a" }), cite(2, { docId: "b" }), cite(3, { docId: "a" })];
    const left = withhold(list, new Set(["a"]));
    expect(left.map(isWithheld)).toEqual([true, false, true]);
    expect(left.map((c) => c.index)).toEqual([1, 2, 3]);
    expect(left[0]).toMatchObject({ title: "", filename: "", snippet: "", evidenceId: null });
    expect(left[1]).toBe(list[1] as ChatCitationDto);
    expect(withhold(list, new Set())).toBe(list);
  });

  test("the card names it unavailable and offers nothing to open", () => {
    const html = renderToStaticMarkup(
      <SourcesCard text={ANSWER} citations={sources} activeSource={null} onOpenSource={noop} />,
    );
    expect(html).toContain("Source unavailable");
    expect(html).not.toContain("p.20");
    expect(html.match(/<button/g)).toHaveLength(1);
    expect(html).toContain("Policy 1");
  });

  test("its marker stays in the answer and explains itself without a quote", () => {
    const html = renderToStaticMarkup(
      <CitedText
        text={ANSWER}
        citations={sources}
        activeSource={null}
        onOpenSource={noop}
        defaultOpenCite={2}
      />,
    );
    expect(html).toContain('aria-label="Source 2: unavailable"');
    expect(html).toContain("you no longer have access");
    expect(html).not.toContain("Open source");
    expect(html).not.toContain("Copy quote");
  });

  test("the viewer keeps its place in the list and never asks for the document", () => {
    const api = { getKbDocument: () => new Promise<never>(() => undefined) };
    const html = renderToStaticMarkup(
      <CitationViewer
        citations={sources}
        activeIndex={2}
        onSelect={noop}
        onClose={noop}
        api={api}
      />,
    );
    expect(html).toContain("Source unavailable");
    expect(html).toContain("Source 2 of 2");
    expect(html).not.toContain("Loading the full document");
    expect(html).not.toContain("src-paper");
  });
});

describe("full-document viewer", () => {
  const PAGES = [
    "Clause 1. Definitions apply throughout.",
    "4.1 Invoices state the PO number.\n\n4.2 Payment is due within  thirty days\nof a valid invoice.",
    "Clause 9. Governing law.",
  ];
  const doc = { pages: PAGES, contentText: PAGES.join("\n\n") };
  const at2 = cite(1, {
    page: 2,
    snippet: "Payment is due within thirty days of a valid invoice.",
  });

  test("finds the quoted passage across whitespace and case drift", () => {
    const page = PAGES[1] ?? "";
    const hit = highlightPassage(page, "payment is due within thirty days of a valid invoice.");
    expect(hit?.match).toBe("Payment is due within  thirty days\nof a valid invoice.");
    expect(`${hit?.before}${hit?.match}${hit?.after}`).toBe(page);
    expect(highlightPassage("4.1 Invoices", "4.1")).toEqual({
      before: "",
      match: "4.1",
      after: " Invoices",
    });
    expect(highlightPassage(page, "Not on this page")).toBeNull();
    expect(highlightPassage(page, "   ")).toBeNull();
  });

  test("renders the cited page with the passage marked and real page navigation", () => {
    const html = renderToStaticMarkup(
      <DocumentPages doc={doc} citation={at2} page={2} onPage={noop} />,
    );
    expect(html).toContain("Page 2 of 3");
    expect(html).toMatch(/<mark class="src-paper__mark" data-cite="1">.*Payment is due within/);
    expect(html).toContain("4.1 Invoices state the PO number.");
    expect(html).not.toMatch(/aria-label="Previous page"[^>]*disabled/);
    expect(html).not.toMatch(/aria-label="Next page"[^>]*disabled/);
    expect(html).not.toContain("Back to p.");
  });

  test("other pages show their own text, clamp at the ends, and offer a way back", () => {
    const first = renderToStaticMarkup(
      <DocumentPages doc={doc} citation={at2} page={1} onPage={noop} />,
    );
    expect(first).toContain("Page 1 of 3");
    expect(first).toContain("Clause 1. Definitions");
    expect(first).not.toContain("src-paper__mark");
    expect(first).toMatch(
      /disabled=""[^>]*aria-label="Previous page"|aria-label="Previous page"[^>]*disabled=""/,
    );
    expect(first).toContain("Back to p.2");
    const past = renderToStaticMarkup(
      <DocumentPages doc={doc} citation={at2} page={99} onPage={noop} />,
    );
    expect(past).toContain("Page 3 of 3");
    expect(past).toMatch(
      /disabled=""[^>]*aria-label="Next page"|aria-label="Next page"[^>]*disabled=""/,
    );
  });

  test("a passage the page text does not contain falls back to the quote callout", () => {
    const html = renderToStaticMarkup(
      <DocumentPages doc={doc} citation={cite(3, { page: 2 })} page={2} onPage={noop} />,
    );
    expect(html).toContain('class="src-paper__quote" data-cite="3"');
    expect(html).toContain("Passage number 3.");
  });

  test("with an api the viewer starts loading the document instead of the snippet only", () => {
    const api = { getKbDocument: () => new Promise<never>(() => undefined) };
    const html = renderToStaticMarkup(
      <CitationViewer citations={CITES} activeIndex={1} onSelect={noop} onClose={noop} api={api} />,
    );
    expect(html).toContain("Loading the full document");
    expect(html).toContain("Passage number 1.");
    expect(html).toContain("Copy quote");
  });

  test("page and download helpers", () => {
    expect(clampPage(0, 3)).toBe(1);
    expect(clampPage(7, 3)).toBe(3);
    expect(clampPage(2, 0)).toBe(1);
    expect(textFilename("Standard clauses 2026.pdf")).toBe("Standard clauses 2026.txt");
    expect(textFilename("README")).toBe("README.txt");
    expect(documentText(doc)).toBe(PAGES.join("\n\n"));
    expect(documentText({ pages: [], contentText: "raw" })).toBe("raw");
  });

  test("the citation popover offers Copy quote", () => {
    const html = renderToStaticMarkup(
      <CitedText
        text={ANSWER}
        citations={CITES}
        activeSource={null}
        onOpenSource={noop}
        defaultOpenCite={1}
      />,
    );
    expect(html).toContain("Copy quote");
  });
});
