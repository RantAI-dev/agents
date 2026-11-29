import { describe, expect, test } from "bun:test";
import type { ChatCitationDto, KbCapabilitiesDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { KbEnginePill, engineLabel } from "./KbEngine";
import { KbSearchBar, TemporalFilters } from "./KnowledgeView";
import { SearchInsightsStrip } from "./PassageHits";
import { EMPTY_INSIGHTS, confidenceBand, degradeText, searchKnowledge } from "./kbSearch";

const HIT: ChatCitationDto = {
  index: 1,
  docId: "0193b5c2-0000-7000-8000-00000000d001",
  kbId: "0193b5c2-0000-7000-8000-00000000a001",
  title: "POJK 22",
  filename: "pojk-22.pdf",
  page: 3,
  score: 0.8,
  snippet: "Pasal 5 mengatur batas waktu.",
};

const CAPS: KbCapabilitiesDto = {
  backend: "rantai_kb",
  healthy: true,
  version: "1.0.2",
  tier: "studio",
  extensions: Array.from({ length: 55 }, (_, i) => `x${i}`),
  maxFileBytes: 52_428_800,
  supportsOutline: true,
  supportsTables: true,
  supportsTemporalSearch: true,
  supportsOcr: true,
};

const noop = () => undefined;

describe("hybrid search insights", () => {
  test("keeps confidence, degrades, version warnings and tables, and sends temporal filters", async () => {
    const { api, seen } = mockApi(() =>
      json({
        hits: [{ ...HIT, score: 0.2 }, HIT],
        backend: "rantai_kb",
        confidence: { band: "low", topScore: 0.41, calibrated: true },
        degrades: [{ component: "reranker", reason: "reranker_unavailable" }],
        multiVersionWarning: [{ docKey: "pojk-22", versions: ["2023", "2026.1"] }],
        tables: [{ documentId: HIT.docId, tableId: "t1", title: "Sanksi" }],
      }),
    );
    const res = await searchKnowledge(api, " batas waktu ", [HIT.kbId], {
      asOf: "2025-06-30",
      includeHistory: true,
    });
    expect(seen[0]?.body).toEqual({
      query: "batas waktu",
      kbIds: [HIT.kbId],
      asOf: "2025-06-30T00:00:00Z",
      includeHistory: true,
    });
    expect(res.hits.map((h) => h.score)).toEqual([0.8, 0.2]);
    expect(res.confidence?.band).toBe("low");
    expect(res.degrades).toEqual(["Reranker unavailable; results are not reranked."]);
    expect(res.multiVersionWarning[0]?.docKey).toBe("pojk-22");
    expect(res.tables).toHaveLength(1);
    expect(res.backend).toBe("rantai_kb");
  });

  test("an older server without insights reads as empty, not undefined", async () => {
    const { api, seen } = mockApi(() => json({ hits: [HIT] }));
    const res = await searchKnowledge(api, "x");
    expect(res).toEqual({ hits: [HIT], ...EMPTY_INSIGHTS });
    expect(seen[0]?.body).toEqual({ query: "x" });
  });

  test("bands map to calm labels; degrades read as one line whatever their shape", () => {
    expect(confidenceBand({ band: "high" })).toEqual({ label: "High confidence", tone: "success" });
    expect(confidenceBand({ band: "Medium" })?.label).toBe("Medium confidence");
    expect(confidenceBand({ band: "low" })?.tone).toBe("warning");
    expect(confidenceBand(null)).toBeNull();
    expect(confidenceBand({ band: "unknown" })).toBeNull();
    expect(degradeText("embedder_unavailable")).toBe("Embedder unavailable; keyword search only.");
    expect(
      degradeText({
        component: "rantai_kb",
        reason: "upstream_unavailable_fell_back_to_local_fts",
      }),
    ).toContain("local search answered");
    expect(degradeText({ component: "ocr", reason: "queue_full" })).toBe("ocr: queue full");
    expect(degradeText(42)).toBe("Search ran in a degraded mode.");
  });

  test("the strip shows the band, a version warning callout and the degrade note", () => {
    const html = renderToStaticMarkup(
      <SearchInsightsStrip
        insights={{
          ...EMPTY_INSIGHTS,
          confidence: { band: "medium" },
          degrades: ["Reranker unavailable; results are not reranked."],
          multiVersionWarning: [{ docKey: "pojk-22", versions: ["2023", "2026.1"] }],
        }}
      />,
    );
    expect(html).toContain("Medium confidence");
    expect(html).toContain("Several versions matched");
    expect(html).toContain("pojk-22: 2023, 2026.1");
    expect(html).toContain("Reranker unavailable");
    expect(renderToStaticMarkup(<SearchInsightsStrip insights={EMPTY_INSIGHTS} />)).toBe("");
  });

  test("the search bar renders insights only after a search, and filters only when temporal", () => {
    const state = {
      query: "batas",
      status: "done" as const,
      hits: [HIT],
      message: null,
      insights: { ...EMPTY_INSIGHTS, confidence: { band: "high" } },
    };
    const temporal = renderToStaticMarkup(
      <KbSearchBar
        state={state}
        onQueryChange={noop}
        onSearch={noop}
        temporal
        onFiltersChange={noop}
      />,
    );
    expect(temporal).toContain("High confidence");
    expect(temporal).toContain("Point in time");
    const plain = renderToStaticMarkup(
      <KbSearchBar
        state={{ ...state, status: "searching" }}
        onQueryChange={noop}
        onSearch={noop}
      />,
    );
    expect(plain).not.toContain("High confidence");
    expect(plain).not.toContain("Point in time");
    const open = renderToStaticMarkup(
      <TemporalFilters filters={{ asOf: "2025-06-30", includeHistory: true }} onChange={noop} />,
    );
    expect(open).toContain('value="2025-06-30"');
    expect(open).toContain("Include version history");
    expect(open).toContain("checked");
  });

  test("the engine pill names the backend, its health, OCR and the format count", () => {
    const html = renderToStaticMarkup(<KbEnginePill caps={CAPS} />);
    expect(html).toContain("RantAI-KB · Studio");
    expect(html).toContain("is-ok");
    expect(html).toContain("OCR");
    expect(html).toContain("55 formats");
    const local = renderToStaticMarkup(
      <KbEnginePill caps={{ ...CAPS, backend: "local", healthy: false, supportsOcr: false }} />,
    );
    expect(local).toContain("Local FTS");
    expect(local).toContain("is-down");
    expect(local).not.toContain(">OCR<");
    expect(engineLabel({ backend: "rantai_kb", tier: "" })).toBe("RantAI-KB");
  });
});
