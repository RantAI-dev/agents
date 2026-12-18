import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { DeckPlayer, SlideView, splitColumns, splitMetric, visualOf } from "./DeckPlayer";
import { type DeckDocument, validatePrismDeck } from "./prismModel";
import { deckKeyStep } from "./prismRuntime";

const DECK: DeckDocument = {
  title: "Q3 Review",
  themeId: "default",
  aspectRatio: "16:9",
  slides: [
    { slideNumber: 1, layoutKind: "title", heading: "Q3 Review", bullets: ["Board update"] },
    {
      slideNumber: 2,
      layoutKind: "bullets",
      heading: "Highlights",
      bullets: ["Shipped Prisms", "Doubled retention"],
      speakerNotes: "Pause after retention.",
    },
    {
      slideNumber: 3,
      layoutKind: "two_column",
      heading: "Then vs now",
      bullets: ["Manual", "Slow", "---", "Automated", "Fast"],
    },
    {
      slideNumber: 4,
      layoutKind: "metric",
      heading: "Numbers",
      bullets: ["42% — Activation", "Rp 1.2B: Revenue", "3x faster"],
    },
    { slideNumber: 5, layoutKind: "diagram", heading: "Flow", bullets: ["Ask", "Build", "Ship"] },
  ],
};
const BODY = JSON.stringify(DECK);
const offline = apiWithFetch(async () => errorEnvelope(500, "x", "x"));

describe("deck layouts", () => {
  test("all five layout kinds render their own structure", () => {
    const html = DECK.slides.map((s, i) =>
      renderToStaticMarkup(<SlideView slide={s} deckTitle={DECK.title} index={i} total={5} />),
    );
    expect(html[0]).toContain('data-layout="title"');
    expect(html[0]).toContain('<h2 class="dk-h1">Q3 Review</h2>');
    expect(html[0]).toContain('<p class="dk-sub">Board update</p>');
    expect(html[1]).toContain('data-layout="bullets"');
    expect(html[1]).toContain("<li>Doubled retention</li>");
    expect(html[2]).toContain('data-layout="two_column"');
    expect(html[2]?.match(/dk-bullets dk-col/g)).toHaveLength(2);
    expect(html[2]).not.toContain("<li>---</li>");
    expect(html[3]).toContain('data-layout="metric"');
    expect(html[3]).toContain('<span class="dk-metric__value">42%</span>');
    expect(html[3]).toContain('<span class="dk-metric__label">Revenue</span>');
    expect(html[4]).toContain('data-layout="diagram"');
    expect(html[4]?.match(/dk-flow__node/g)).toHaveLength(3);
    expect(html[4]).toContain("5 / 5");
  });

  test("every shared case shows what the server's deck page shows", () => {
    const at = new URL("../../../../../../tests/fixtures/deck-render.json", import.meta.url);
    const { cases } = JSON.parse(readFileSync(at, "utf8")) as {
      cases: { name: string; deck: DeckDocument; slides: Record<string, unknown>[] }[];
    };
    expect(cases.length).toBeGreaterThan(0);
    const texts = (html: string, re: RegExp) => [...html.matchAll(re)].map((m) => m[1] ?? "");
    const li = (html: string) => texts(html, /<li>([^<]*)<\/li>/g);
    for (const { name, deck, slides } of cases) {
      const shown = deck.slides.map((s, i) => {
        const html = renderToStaticMarkup(
          <SlideView slide={s} deckTitle={deck.title} index={i} total={deck.slides.length} />,
        );
        const layout = /data-layout="([^"]+)"/.exec(html)?.[1];
        const heading = texts(html, /<h2[^>]*>([^<]*)</g)[0];
        const one = (cls: string) => texts(html, new RegExp(`class="${cls}">([^<]*)<`, "g"))[0];
        if (layout === "title") {
          const rest = { subtitle: one("dk-sub") ?? "", meta: one("dk-meta") ?? "" };
          return { layout, eyebrow: one("dk-eyebrow"), heading, ...rest };
        }
        if (layout === "two_column") {
          const [left, right] = texts(html, /<ul[^>]*>(.*?)<\/ul>/g).map(li);
          return { layout, heading, left, right };
        }
        if (layout === "metric") {
          const metrics = html.split('class="dk-metric"').slice(1);
          return {
            layout,
            heading,
            metrics: metrics.map((m) => ({
              value: texts(m, /dk-metric__value">([^<]*)</g)[0],
              label: texts(m, /dk-metric__label">([^<]*)</g)[0] ?? "",
            })),
            notes: texts(html, /dk-metric-note">([^<]*)</g),
          };
        }
        if (layout === "diagram") return { layout, heading, steps: texts(html, /<span>([^<]*)</g) };
        return { layout, heading, bullets: li(html) };
      });
      expect({ name, slides: shown }).toEqual({ name, slides } as never);
    }
  });

  test("metric and column splitting", () => {
    expect(splitMetric("42% — Activation")).toEqual({ value: "42%", label: "Activation" });
    expect(splitMetric("3x faster")).toEqual({ value: "3x", label: "faster" });
    expect(splitMetric("Profit")).toEqual({ value: "Profit", label: "" });
    expect(splitColumns(["a", "b", "c"])).toEqual([["a", "b"], ["c"]]);
    expect(splitColumns(["a", "||", "b", "c"])).toEqual([["a"], ["b", "c"]]);
  });
});

describe("deck player", () => {
  test("keyboard navigation clamps to the deck", () => {
    expect(deckKeyStep("ArrowRight", 0, 5)).toBe(1);
    expect(deckKeyStep(" ", 3, 5)).toBe(4);
    expect(deckKeyStep("ArrowRight", 4, 5)).toBe(4);
    expect(deckKeyStep("ArrowLeft", 0, 5)).toBe(0);
    expect(deckKeyStep("ArrowLeft", 2, 5)).toBe(1);
    expect(deckKeyStep("Home", 3, 5)).toBe(0);
    expect(deckKeyStep("End", 0, 5)).toBe(4);
    expect(deckKeyStep("a", 2, 5)).toBeNull();
  });

  test("renders a 16:9 stage, thumbnails, notes and the controls", () => {
    const html = renderToStaticMarkup(
      <DeckPlayer
        body={BODY}
        title="Q3"
        api={offline}
        prismId="p"
        version={1}
        initialIndex={1}
        initialNotes
      />,
    );
    expect(html).toContain('tabindex="0"');
    expect(html).toContain('aria-roledescription="slide deck"');
    expect(html).toContain("slide 2 of 5");
    expect(html).toContain("Pause after retention.");
    expect(html.match(/class="dk-thumb[ "]/g)).toHaveLength(5);
    expect(html).toContain('aria-current="true"');
    for (const l of ["Notes", "Fullscreen", "Print", "HTML", "Audit layout"]) {
      expect(html).toContain(`${l}</button>`);
    }
  });

  test("notes that are not text open as no notes instead of crashing", () => {
    const odd = JSON.stringify({
      ...DECK,
      slides: DECK.slides.map((slide, i) =>
        i === 1 ? { ...slide, speakerNotes: 42 } : i === 2 ? { ...slide, speakerNotes: {} } : slide,
      ),
    });
    for (const initialIndex of [1, 2]) {
      const html = renderToStaticMarkup(
        <DeckPlayer
          body={odd}
          title="Q3"
          api={offline}
          prismId="p"
          version={1}
          initialIndex={initialIndex}
          initialNotes
        />,
      );
      expect(html).toContain("No notes for this slide.");
    }
  });

  test("audit status is honest: passed, failed or not run", () => {
    const audit = (layoutStatus: string, violations: unknown[] = []) =>
      renderToStaticMarkup(
        <DeckPlayer
          body={BODY}
          title="Q3"
          api={offline}
          prismId="p"
          version={1}
          initialAudit={{
            kind: "checked",
            result: {
              valid: true,
              layoutOk: layoutStatus === "passed",
              layoutStatus,
              layoutViolations: violations as never,
              deckError: null,
            },
          }}
        />,
      );
    expect(audit("passed")).toContain("Layout passed");
    const failed = audit("failed", [{ horizontal_overflow: 24 }]);
    expect(failed).toContain("Layout failed");
    expect(failed).toContain("Horizontal overflow: 24px");
    expect(audit("not_run")).toContain("Layout not run");
  });

  test("the audit asks for a real browser run", async () => {
    const { api, seen } = mockApi(() =>
      json({ valid: true, layoutOk: true, layoutStatus: "passed", layoutViolations: [] }),
    );
    await validatePrismDeck(api, BODY, true);
    expect(seen[0]?.path).toBe("/v1/sandbox/validate-deck");
    expect(seen[0]?.body).toMatchObject({ auditInBrowser: true, deck: { title: "Q3 Review" } });
  });

  test("invalid JSON shows a note instead of a player", () => {
    expect(renderToStaticMarkup(<DeckPlayer body="{oops" title="x" />)).toContain(
      "isn&#x27;t valid JSON",
    );
  });
});

describe("deck visuals", () => {
  const media = { "asset:a2": "http://localhost/media/a2" };
  const withVisual = (
    visual: {
      ref: string;
      alt?: string;
      fit?: "contain" | "cover";
      position?: "left" | "right" | "background";
    },
    index = 1,
  ): DeckDocument["slides"][number] => ({
    slideNumber: index + 1,
    layoutKind: "bullets",
    heading: "Visual slide",
    bullets: ["One line"],
    visual,
  });

  test("defaults to contain on the right and keeps left/right/background distinct", () => {
    const slide = withVisual({ ref: "asset:a2", alt: "HR dashboard" });
    expect(visualOf(slide)).toEqual({
      ref: "asset:a2",
      alt: "HR dashboard",
      fit: "contain",
      position: "right",
    });
    const right = renderToStaticMarkup(
      <SlideView slide={slide} deckTitle="Q3" index={0} total={1} media={media} />,
    );
    expect(right).toContain("dk-slide--visual-right");
    expect(right).toContain("dk-slide__body--split");
    expect(right).toContain("dk-visual__img--contain");
    expect(right).toContain('src="http://localhost/media/a2"');
    expect(right).toContain('alt="HR dashboard"');

    const left = renderToStaticMarkup(
      <SlideView
        slide={withVisual({ ref: "asset:a2", alt: "", fit: "cover", position: "left" })}
        deckTitle="Q3"
        index={0}
        total={1}
        media={media}
      />,
    );
    expect(left).toContain("dk-slide--visual-left");
    expect(left).toContain("dk-visual__img--cover");
    expect(left).toContain('alt=""');

    const background = renderToStaticMarkup(
      <SlideView
        slide={withVisual({ ref: "asset:a2", alt: "Backdrop", position: "background" })}
        deckTitle="Q3"
        index={0}
        total={1}
        media={media}
      />,
    );
    expect(background).toContain("dk-slide--visual-background");
    expect(background).toContain("dk-visual--background");
    expect(background).not.toContain("dk-slide__body--split");
  });

  test("missing or failed images show an accessible fallback and loading is announced", () => {
    const slide = withVisual({ ref: "asset:a2", alt: "HR dashboard" });
    const missing = renderToStaticMarkup(
      <SlideView slide={slide} deckTitle="Q3" index={0} total={1} media={{}} />,
    );
    expect(missing).toContain('role="img"');
    expect(missing).toContain('aria-label="Image unavailable: HR dashboard"');
    expect(missing).not.toContain("<img");

    const loading = renderToStaticMarkup(
      <SlideView slide={slide} deckTitle="Q3" index={0} total={1} mediaLoading />,
    );
    expect(loading).toContain("<output");
    expect(loading).toContain("Loading image…");
  });

  test("the player passes media to the stage, thumbnails and print copy", () => {
    const body = JSON.stringify({
      ...DECK,
      slides: [withVisual({ ref: "asset:a2", alt: "HR dashboard" }, 0)],
    });
    const html = renderToStaticMarkup(<DeckPlayer body={body} title="Q3" media={media} />);
    expect(html.match(/src="http:\/\/localhost\/media\/a2"/g)).toHaveLength(3);
  });
});
