import { describe, expect, test } from "bun:test";
import type { PrismCommentDto } from "@rantai/api-client";
import { locate } from "./commentSpots";
import { buildCommentsFixPayload, groupCommentThreads, needsReview } from "./prismComments";

const SHOP = `<main>
  <button class="buy">Buy</button>
  <img src="a.png">
  <button class="buy">Buy</button>
  <p class="note">Ships in
    two days</p>
</main>`;

describe("finding a comment's place in the source", () => {
  test("the second of two equal buttons is the second in the source", () => {
    const pick = { quotedText: "Buy", openTag: '<button class="buy">', nth: 2, of: 2 };
    expect(locate("html", SHOP, pick, true)).toEqual({
      type: "found",
      line: 4,
      excerpt: '<button class="buy">Buy</button>',
    });
  });

  test("a position says nothing when the source repeats differently, or in another version", () => {
    const pick = { quotedText: "Buy", openTag: '<button class="buy">', nth: 2, of: 3 };
    const unclear = { type: "unclear" as const, lines: [2, 4] };
    expect(locate("html", SHOP, pick, true)).toEqual(unclear);
    expect(locate("html", SHOP, { ...pick, of: 2 }, false)).toEqual(unclear);
  });

  test("a twin that is gone leaves the other twin unsure, not found (N14)", () => {
    const v2 = SHOP.replace('\n  <button class="buy">Buy</button>\n  <p', "\n  <p");
    const second = { quotedText: "Buy", openTag: '<button class="buy">', nth: 2, of: 2 };
    expect(locate("html", v2, second, false)).toEqual({ type: "unclear", lines: [2] });
    expect(locate("html", v2, { openTag: '<button class="buy">' }, false).type).toBe("unclear");
    expect(locate("html", v2, { quotedText: "Ships in two days" }, false).type).toBe("found");
  });

  test("text over two lines, an element without text, and a place that is gone", () => {
    expect(locate("html", SHOP, { quotedText: "Ships in two days" }, true)).toMatchObject({
      line: 5,
    });
    expect(locate("html", SHOP, { openTag: '<img src="a.png">' }, true)).toMatchObject({ line: 3 });
    const b = { quotedText: "b", openTag: "<li>", nth: 1, of: 1 };
    expect(locate("html", "<ul>\n<li>abba</li>\n<li> b</li>\n</ul>", b, true)).toMatchObject({
      line: 3,
    });
    expect(locate("html", SHOP, { quotedText: "Sold out" }, true)).toEqual({ type: "missing" });
  });

  test("React source has className, and text that a list draws can be found in its data", () => {
    const app = 'const items = ["Tea", "Coffee"];\nreturn <b className="md:w-[3px] x">{n}</b>;';
    expect(locate("react", app, { openTag: '<b class="md:w-[3px] x">' }, true)).toMatchObject({
      line: 2,
    });
    expect(locate("react", app, { quotedText: "Coffee", nth: 1, of: 1 }, true)).toMatchObject({
      line: 1,
    });
  });
});

describe("what the AI is told", () => {
  const comment = (over: Partial<PrismCommentDto>): PrismCommentDto => ({
    id: "c1",
    prismId: "p1",
    version: 3,
    authorLabel: "Ana",
    anchorKind: "element",
    anchor: { quotedText: "Buy", openTag: '<button class="buy">', nth: 2, of: 2 },
    body: "Make it green",
    status: "open",
    createdAt: "2026-12-14T09:00:00Z",
    ...over,
  });
  const told = (c: PrismCommentDto) =>
    buildCommentsFixPayload("Shop", "html", 3, SHOP, groupCommentThreads([c]));

  test("the exact source line, and to leave its look-alikes alone", () => {
    const payload = told(comment({}));
    expect(payload).toContain("number 2 of 2 that look the same");
    expect(payload).toContain('source line 4: `<button class="buy">Buy</button>`');
    expect(payload).toContain("Change only the place each comment points to");
  });

  test("an older comment that cannot be placed for sure needs a person, not the AI", () => {
    const v4 = SHOP.replace('\n  <button class="buy">Buy</button>\n  <p', "\n  <p");
    expect(needsReview(comment({ version: 3 }), "html", 4, v4)).toBe(true);
    expect(needsReview(comment({ version: 4 }), "html", 4, v4)).toBe(false);
    const general = comment({ version: 1, anchorKind: "general", anchor: {} });
    expect(needsReview(general, "html", 4, v4)).toBe(false);
    expect(told(general)).toContain("the whole document | made on v1");
    expect(told(comment({}))).toContain("change none of them");
  });

  test("a line comment from an older version is found again by its code", () => {
    const anchor = { lineStart: 9, lineEnd: 9, codeSnippet: '<img src="a.png">' };
    const payload = told(comment({ version: 1, anchorKind: "code_line", anchor }));
    expect(payload).toContain("source line 3");
    expect(payload).toContain("made on v1");
    expect(payload).not.toContain("line 9");
    const gone = { lineStart: 9, codeSnippet: "<video>" };
    expect(told(comment({ version: 1, anchorKind: "code_line", anchor: gone }))).toContain(
      "not found in this version",
    );
  });
});
