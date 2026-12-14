import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { thumbOf, whenRoom } from "./PrismThumb";

const draw = (kind: Parameters<typeof thumbOf>[0]["kind"], source: string) =>
  renderToStaticMarkup(thumbOf({ kind, source }));

describe("what a Prism card shows", () => {
  test("a document opens with its own words, without the marks", () => {
    const html = draw("markdown", "# Plan Kasir\n\nTiga **tahap** kerja.");
    expect(html).toContain("<strong>Plan Kasir</strong>");
    expect(html).toContain("Tiga tahap kerja.");
  });

  test("a deck shows its first slide", () => {
    const slide = (heading: string) => ({ layoutKind: "title", heading, bullets: ["Q3"] });
    const html = draw(
      "deck",
      JSON.stringify({ title: "Strategi", slides: [slide("Tumbuh"), slide("Akhir")] }),
    );
    expect(html).toContain("Tumbuh");
    expect(html).not.toContain("Akhir");
  });

  test("a deck with a slide missing its fields is still drawn", () => {
    const deck = (slides: unknown[]) => JSON.stringify({ title: "Review", slides });
    for (const layoutKind of ["title", "bullets", "two_column", "metric", "diagram", "other"]) {
      expect(draw("deck", deck([{ layoutKind, heading: "Hello" }]))).toContain("Hello");
    }
    expect(draw("deck", deck([{ layoutKind: "title", bullets: ["Q3", 4] }]))).toContain("Q3");
    expect(thumbOf({ kind: "deck", source: deck([null]) })).toBeNull();
  });

  test("a drawing is an image, so nothing in it can run", () => {
    const html = draw("svg", '<svg onload="alert(1)"><script>alert(1)</script></svg>');
    expect(html).toStartWith('<img class="pt-image" src="data:image/svg+xml');
    expect(html).not.toContain("<script");
  });

  test("code is shown as text", () => {
    expect(draw("code", "print('<b>hi</b>')")).toContain("&lt;b&gt;hi");
  });

  test("nothing to draw leaves the cover in place", () => {
    expect(thumbOf({ kind: "deck", source: "not json" })).toBeNull();
    expect(thumbOf({ kind: "markdown", source: "  " })).toBeNull();
  });
});

describe("loading a gallery", () => {
  test("three at a time, and none for a card that has left", async () => {
    let running = 0;
    let most = 0;
    let done = 0;
    const work = async () => {
      running += 1;
      most = Math.max(most, running);
      await new Promise((r) => setTimeout(r, 2));
      running -= 1;
      done += 1;
      return done;
    };
    const jobs = Array.from({ length: 12 }, (_, i) => whenRoom(() => i % 4 !== 3, work));
    const out = await Promise.all(jobs);
    expect(most).toBe(3);
    expect(done).toBe(9);
    expect(out.filter((r) => r === null)).toHaveLength(3);
  });

  test("a load that fails gives its place back", async () => {
    const fail = () =>
      whenRoom(
        () => true,
        () => Promise.reject(new Error("no")),
      );
    await Promise.allSettled([fail(), fail(), fail(), fail()]);
    expect(
      await whenRoom(
        () => true,
        async () => "ok",
      ),
    ).toBe("ok");
  });
});
