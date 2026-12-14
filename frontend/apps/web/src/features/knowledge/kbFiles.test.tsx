import { describe, expect, test } from "bun:test";
import type { KbDocumentDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { DocumentGrid, PreviewArt } from "./DocumentCards";
import { ConfigNotice } from "./KnowledgeView";
import {
  arrangeDocuments,
  documentFacts,
  fileKind,
  fileLabel,
  pageSnippet,
  parseDelimited,
} from "./kbFiles";

const DOC: KbDocumentDto = {
  id: "d1",
  kbId: "k1",
  title: "Kebijakan Perjalanan",
  filename: "kebijakan.pdf",
  sourceType: "document",
  pageCount: 3,
  status: "ready",
  contentText: "",
  createdAt: "2026-12-14T08:30:00.000Z",
};

const doc = (over: Partial<KbDocumentDto>): KbDocumentDto => ({ ...DOC, ...over });
const noop = () => undefined;

describe("what a document is", () => {
  test("the extension decides how it is shown; pasted text has none", () => {
    expect(fileKind(doc({ filename: "A.PDF" }))).toBe("pdf");
    expect(fileKind(doc({ filename: "q4.xlsx" }))).toBe("sheet");
    expect(fileKind(doc({ filename: "foto.webp" }))).toBe("image");
    // No browser draws these two, so their text is shown instead.
    expect(fileKind(doc({ filename: "scan.tiff" }))).toBe("office");
    expect(fileKind(doc({ filename: "surat.docx" }))).toBe("office");
    expect(fileKind(doc({ filename: "app.log" }))).toBe("text");
    expect(fileKind(doc({ filename: "catatan", sourceType: "note" }))).toBe("markdown");
    expect(fileLabel(doc({ filename: "jam.md", sourceType: "note" }))).toBe("Note");
  });

  test("pages are named only for formats that have them", () => {
    expect(documentFacts(DOC).slice(0, 2)).toEqual(["PDF", "3 pages"]);
    expect(documentFacts(doc({ pageCount: 1 }))[1]).toBe("1 page");
    expect(documentFacts(doc({ filename: "a.csv", pageCount: 1 }))).toHaveLength(2);
  });
});

describe("arranging the library", () => {
  const docs = [
    doc({ id: "a", title: "Bab 10", createdAt: "2026-01-01T00:00:00Z" }),
    doc({ id: "b", title: "Bab 2", createdAt: "2026-03-01T00:00:00Z", status: "failed" }),
    doc({
      id: "c",
      title: "Data",
      filename: "jualan.csv",
      createdAt: "2026-02-01T00:00:00Z",
      docKey: "sales",
    }),
  ];
  const ids = (over: Partial<Parameters<typeof arrangeDocuments>[1]>) =>
    arrangeDocuments(docs, { query: "", status: "all", sort: "newest", ...over }).map((d) => d.id);

  test("sorts by date, by name with numbers in order, and by type", () => {
    expect(ids({})).toEqual(["b", "c", "a"]);
    expect(ids({ sort: "name" })).toEqual(["b", "a", "c"]);
    expect(ids({ sort: "type" })).toEqual(["c", "b", "a"]);
    expect(docs.map((d) => d.id)).toEqual(["a", "b", "c"]);
  });

  test("filters by words in the title, file name or key, and by status", () => {
    expect(ids({ query: " JUALAN " })).toEqual(["c"]);
    expect(ids({ query: "sales" })).toEqual(["c"]);
    expect(ids({ status: "failed" })).toEqual(["b"]);
    expect(ids({ status: "failed", query: "data" })).toEqual([]);
  });
});

describe("the miniature on a card", () => {
  test("delimited text keeps quoted commas, doubled quotes and line breaks in a cell", () => {
    expect(parseDelimited('a,b\r\n"x, y","say ""hi"""\n"two\nlines",3', ",", 9)).toEqual([
      ["a", "b"],
      ["x, y", 'say "hi"'],
      ["two\nlines", "3"],
    ]);
    expect(parseDelimited("a\tb\n1\t2\n3\t4", "\t", 2)).toHaveLength(2);
    expect(parseDelimited("", ",", 3)).toEqual([]);
  });

  test("the opening loses its markdown marks; a long first line stays in the body", () => {
    expect(pageSnippet("# Panduan\n\n**Halo** tim\n- satu\n- dua")).toEqual({
      heading: "Panduan",
      body: "Halo tim\nsatu\ndua",
    });
    const long = "kata ".repeat(30).trim();
    expect(pageSnippet(long)).toEqual({ heading: null, body: long });
    expect(pageSnippet(" \n ")).toEqual({ heading: null, body: "" });
  });

  test("a spreadsheet shows cells, a text shows its opening, an unread one its icon", () => {
    const art = (d: KbDocumentDto, text: string | null) =>
      renderToStaticMarkup(
        <PreviewArt doc={d} preview={text === null ? { kind: "none" } : { kind: "text", text }} />,
      );
    expect(art(doc({ filename: "a.csv" }), "kota,jumlah\nMedan,80")).toContain("<td>Medan</td>");
    expect(art(DOC, "Judul\nIsi dokumen")).toContain("<strong>Judul</strong>");
    expect(art(DOC, null)).toContain("<svg");
    // File text is data: it can never become markup.
    expect(art(DOC, "<img src=x onerror=alert(1)>")).not.toContain("<img");
  });

  test("a card opens by link where the host has addresses, by button where it has none", () => {
    const { api } = mockApi(() => json({}));
    const grid = (hrefFor?: (d: KbDocumentDto) => string) =>
      renderToStaticMarkup(
        <DocumentGrid
          api={api}
          docs={[DOC]}
          busy={false}
          canEdit
          hrefFor={hrefFor}
          onOpen={noop}
          onRetry={noop}
          onDownload={noop}
          onDelete={noop}
        />,
      );
    expect(grid((d) => `/knowledge/k1/${d.id}`)).toContain('href="/knowledge/k1/d1"');
    expect(grid()).not.toContain("href=");
  });
});

describe("original file and settings", () => {
  test("the file is fetched as bytes from the document's own route", async () => {
    const { api, seen } = mockApi(
      () => new Response("%PDF-1.7", { headers: { "Content-Type": "application/pdf" } }),
    );
    expect(await (await api.getKbDocumentFile("k1", "d/1")).text()).toBe("%PDF-1.7");
    expect(seen[0]?.path).toBe("/v1/kb/k1/documents/d%2F1/file");
    const { api: gone } = mockApi(() =>
      json({ error: { code: "not_found", message: "Not found." } }, 404),
    );
    await expect(gone.getKbDocumentFile("k1", "d1")).rejects.toThrow("Not found.");
  });

  test("a wrong service key is said once, in words an admin can act on", () => {
    const notice = (configProblem: string | null) =>
      renderToStaticMarkup(<ConfigNotice caps={{ configProblem } as never} />);
    expect(notice("key_rejected")).toContain("rejects this server");
    expect(notice("key_scope_missing")).toContain("missing a permission");
    expect(notice(null)).toBe("");
  });
});
