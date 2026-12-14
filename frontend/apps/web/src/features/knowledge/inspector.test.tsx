import { describe, expect, test } from "bun:test";
import type { KbDocumentDto, RemoteSectionDto, RemoteTableDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { DocumentViewer } from "./DocumentViewer";
import { OutlinePane } from "./OutlinePane";
import { QueryResultTable, TableCard, TablesPane } from "./TablesPane";
import {
  buildTableQuery,
  cellText,
  load,
  pageRange,
  parseTableQuery,
  tableColumns,
} from "./inspector";

const SECTIONS: RemoteSectionDto[] = [
  { id: "s1", title: "Ketentuan Umum", marker: "bab", level: 1, pageStart: 1, pageEnd: 4 },
  { id: "s2", title: "Definisi", marker: "pasal", level: 2, pageStart: 2, pageEnd: 2 },
  { id: "s3", title: "Lampiran", marker: "heading", level: 1 },
];

const TABLE: RemoteTableDto = {
  id: "t1",
  title: "Sanksi administratif",
  header: ["pasal", "denda_idr"],
  manifest: {
    columns: [
      { name: "pasal", type: "text" },
      { name: "denda_idr", dtype: "int" },
    ],
    row_count: 12,
  },
};

const DOC: KbDocumentDto = {
  id: "0193b5c2-0000-7000-8000-00000000d001",
  kbId: "0193b5c2-0000-7000-8000-00000000a001",
  title: "POJK 22 2023",
  filename: "pojk-22.pdf",
  sourceType: "document",
  pageCount: 48,
  status: "ready",
  contentText: "",
  docVersion: "2026.1",
  createdAt: "2026-11-28T08:30:00.000Z",
};

const noop = () => undefined;

describe("document inspector", () => {
  test("outline shows markers, titles, page ranges and the active section's exact text", () => {
    const html = renderToStaticMarkup(
      <OutlinePane
        structure={{ kind: "ready", data: { sections: SECTIONS, estimatedChars: 18400 } }}
        content={{ kind: "ready", data: { text: "Dalam Peraturan ini yang dimaksud dengan…" } }}
        activeId="s2"
        onSelect={noop}
      />,
    );
    expect(html).toContain(">bab<");
    expect(html).toContain(">pasal<");
    expect(html).toContain("p.1–4");
    expect(html).toContain("p.2<");
    expect(html).toContain('aria-current="true"');
    expect(html).toContain("3 sections");
    expect(html).not.toContain(">heading<");
    expect(html).toContain('<h3 class="kbi-reader__head">Definisi</h3>');
    expect(html).toContain("Dalam Peraturan ini");
    // The nested pasal is indented under its bab.
    expect(html).toContain("padding-left:14px");
  });

  test("no outline falls back to the whole text; loading and errors say so", () => {
    const flat = renderToStaticMarkup(
      <OutlinePane
        structure={{ kind: "ready", data: { sections: [] } }}
        content={{ kind: "ready", data: { text: "Whole document." } }}
        activeId={null}
        onSelect={noop}
      />,
    );
    expect(flat).toContain("No outline for this document");
    expect(flat).toContain("Full document");
    expect(flat).toContain("Whole document.");
    const loading = renderToStaticMarkup(
      <OutlinePane
        structure={{ kind: "loading" }}
        content={{ kind: "idle" }}
        activeId={null}
        onSelect={noop}
      />,
    );
    expect(loading).toContain("Loading outline");
    const failed = renderToStaticMarkup(
      <OutlinePane
        structure={{ kind: "error", message: "Outline unavailable." }}
        content={{ kind: "idle" }}
        activeId={null}
        onSelect={noop}
      />,
    );
    expect(failed).toContain('role="alert"');
    expect(failed).toContain("Outline unavailable.");
  });

  test("tables list typed column chips, and an empty list says nothing was extracted", () => {
    const html = renderToStaticMarkup(
      <TableCard table={TABLE} index={0} result={{ kind: "idle" }} onRun={noop} />,
    );
    expect(html).toContain("Sanksi administratif");
    expect(html).toContain("2 columns · 12 rows");
    expect(html).toContain(">denda_idr<");
    expect(html).toContain(">int<");
    expect(html).toContain("Run query");
    const none = renderToStaticMarkup(
      <TablesPane tables={{ kind: "ready", data: [] }} results={{}} onRun={noop} />,
    );
    expect(none).toContain("No tables were extracted");
    expect(tableColumns({ id: "t", header: ["a"] })).toEqual([{ name: "a", type: null }]);
  });

  test("a query result shows rows and a receipt of what was matched, excluded and warned", () => {
    const html = renderToStaticMarkup(
      <QueryResultTable
        result={{
          columns: ["pasal", "denda_idr"],
          rows: [
            ["5", 1_000_000],
            ["7", null],
          ],
          rows_matched: 2,
          excluded_derived_rows: 1,
          suppressed_groups: 0,
          warnings: ["Totals row excluded"],
        }}
      />,
    );
    expect(html).toContain("<b>2</b> rows matched");
    expect(html).toContain("1 derived rows excluded");
    expect(html).not.toContain("groups suppressed");
    expect(html).toContain("Totals row excluded");
    expect(html).toContain("1000000");
    expect(html).toContain("—");
  });

  test("the visual builder speaks the service's grammar and types numbers by their column", () => {
    const columns = tableColumns(TABLE);
    const form = {
      limit: "10",
      filter: { column: "denda_idr", op: ">", value: " 500 " },
      order: { column: "pasal", dir: "desc" as const },
    };
    expect(buildTableQuery(columns, form)).toEqual({
      limit: 10,
      filter: [{ column: "denda_idr", op: ">", value: 500 }],
      order_by: [{ key: "pasal", dir: "desc" }],
    });
    const text = { ...form, filter: { column: "pasal", op: "=", value: "5" }, limit: "x" };
    expect(buildTableQuery(columns, text)).toMatchObject({
      limit: 25,
      filter: [{ column: "pasal", op: "=", value: "5" }],
    });
    const none = {
      ...form,
      filter: { ...form.filter, value: " " },
      order: { ...form.order, column: "" },
    };
    expect(buildTableQuery(columns, none)).toEqual({ limit: 10 });
  });

  test("the query is JSON, never SQL: limit by default, override merged, junk refused", () => {
    expect(parseTableQuery(25, "")).toEqual({ ok: true, query: { limit: 25 } });
    expect(parseTableQuery(9999, "")).toEqual({ ok: true, query: { limit: 500 } });
    expect(parseTableQuery(10, '{"filter":[{"column":"pasal","op":"=","value":"5"}]}')).toEqual({
      ok: true,
      query: { filter: [{ column: "pasal", op: "=", value: "5" }], limit: 10 },
    });
    expect(parseTableQuery(10, '{"limit":3}')).toEqual({ ok: true, query: { limit: 3 } });
    expect(parseTableQuery(10, "SELECT * FROM t").ok).toBe(false);
    expect(parseTableQuery(10, "[1]").ok).toBe(false);
    expect(pageRange({ pageStart: null, pageEnd: null })).toBeNull();
    expect(cellText(1.5)).toBe("1.50");
  });

  test("a document opens on its preview, with the other modes beside it", () => {
    const { api } = mockApi(() => json({}));
    const kb = {
      id: DOC.kbId,
      name: "Peraturan",
      description: "",
      documentCount: 1,
      externalKbId: "",
      createdAt: DOC.createdAt,
    };
    const view = (canEdit: boolean) =>
      renderToStaticMarkup(
        <DocumentViewer
          api={api}
          kb={{ ...kb, canEdit }}
          doc={DOC}
          caps={null}
          busy={false}
          onBack={noop}
          onDownload={noop}
          onDelete={noop}
          onRetry={noop}
          onChanged={noop}
        />,
      );
    const html = view(true);
    expect(html).toContain("POJK 22 2023");
    expect(html).toContain("v2026.1");
    expect(html).toContain("PDF · 48 pages");
    expect(html).toMatch(/aria-selected="true"[^>]*>Preview</);
    expect(html).toContain(">Text<");
    expect(html).toContain(">Versions<");
    expect(html).toContain("Delete");
    expect(view(false)).not.toContain("Delete");
  });

  test("a section on a page offers that page of the original file", () => {
    const pane = (onOpenPage?: () => void) =>
      renderToStaticMarkup(
        <OutlinePane
          structure={{ kind: "ready", data: { sections: SECTIONS } }}
          content={{ kind: "ready", data: { text: "Isi" } }}
          activeId="s2"
          onSelect={noop}
          onOpenPage={onOpenPage}
        />,
      );
    expect(pane(noop)).toContain("Open page 2");
    expect(pane()).not.toContain("Open page");
  });

  test("the loaders hit structure, section content and table query routes", async () => {
    const { api, seen } = mockApi((req) =>
      req.path.includes("/query") ? json({ columns: [], rows: [], rows_matched: 0 }) : json({}),
    );
    await load(() => api.getKbDocumentStructure(DOC.kbId, DOC.id));
    await load(() =>
      api.getKbDocumentContent(DOC.kbId, DOC.id, { section: "s2", maxChars: 12000 }),
    );
    const q = await load(() => api.queryKbTable(DOC.kbId, "t1", { query: { limit: 25 } }));
    expect(q.kind).toBe("ready");
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      `GET /v1/kb/${DOC.kbId}/documents/${DOC.id}/structure`,
      `GET /v1/kb/${DOC.kbId}/documents/${DOC.id}/content?section=s2&maxChars=12000`,
      `POST /v1/kb/${DOC.kbId}/tables/t1/query`,
    ]);
    expect(seen[2]?.body).toEqual({ query: { limit: 25 } });
    const { api: down } = mockApi(() => json({ error: { code: "x", message: "KB down." } }, 502));
    expect(await load(() => down.getKbDocumentStructure(DOC.kbId, DOC.id))).toEqual({
      kind: "error",
      message: "KB down.",
    });
  });
});
