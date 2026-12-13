import { describe, expect, test } from "bun:test";
import type { ChatCitationDto, KbDocumentDto, KbDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { KbCollections } from "./KbCollections";
import { AddDocumentPanel, DocumentRows } from "./KbDocuments";
import { KbSearchBar } from "./KnowledgeView";
import {
  EMPTY_DOC_DRAFT,
  addDocument,
  createKnowledgeBase,
  documentRequest,
  draftFromFile,
  removeDocument,
  removeKnowledgeBase,
  searchPassages,
  statusOf,
} from "./knowledge";

const KB: KbDto = {
  id: "0193b5c2-0000-7000-8000-00000000a001",
  name: "Vendor contracts",
  description: "Signed MSAs and NDAs",
  documentCount: 1,
  externalKbId: "",
  createdAt: "2026-11-28T08:30:00.000Z",
};

const DOC: KbDocumentDto = {
  id: "0193b5c2-0000-7000-8000-00000000d001",
  kbId: KB.id,
  title: "Finance policy 2025",
  filename: "finance-policy.md",
  sourceType: "markdown",
  pageCount: 12,
  status: "ready",
  contentText: "Payment terms longer than 30 days require written approval from Finance.",
  createdAt: "2026-11-28T08:30:00.000Z",
};

function hit(over: Partial<ChatCitationDto> = {}): ChatCitationDto {
  return {
    index: 1,
    docId: DOC.id,
    kbId: KB.id,
    title: DOC.title,
    filename: DOC.filename,
    page: 11,
    score: 0.42,
    snippet: "Terms of up to 90 days may be approved for government buyers only.",
    ...over,
  };
}

const noop = () => undefined;
const asyncFalse = async () => false;

describe("knowledge bases", () => {
  test("create posts the trimmed draft and puts the new KB first; delete removes it", async () => {
    const created: KbDto = { ...KB, id: "0193b5c2-0000-7000-8000-00000000a002", name: "HR" };
    const { api, seen } = mockApi((req) =>
      req.method === "DELETE" ? new Response(null, { status: 204 }) : json(created, 201),
    );
    const out = await createKnowledgeBase(api, [KB], { name: "  HR ", description: "" });
    expect(out.created).toEqual(created);
    expect(out.list.map((k) => k.name)).toEqual(["HR", "Vendor contracts"]);
    expect(await removeKnowledgeBase(api, out.list, created.id)).toEqual([KB]);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ["POST", "/v1/kb", { name: "HR" }],
      ["DELETE", `/v1/kb/${created.id}`, null],
    ]);
  });

  test("a blank name never reaches the server", async () => {
    const { api, seen } = mockApi(() => json(KB, 201));
    const out = await createKnowledgeBase(api, [KB], { name: "   ", description: "x" });
    expect(out).toEqual({ list: [KB], created: null });
    expect(seen).toHaveLength(0);
  });

  test("lists collections with their document count, and Ask in chat on the selected one", () => {
    const html = renderToStaticMarkup(
      <KbCollections
        kbs={[KB, { ...KB, id: "k2", name: "HR", documentCount: 0 }]}
        selectedId={KB.id}
        busy={false}
        onSelect={noop}
        onCreate={asyncFalse}
        onDelete={noop}
        onAsk={noop}
      />,
    );
    expect(html).toContain("Vendor contracts");
    expect(html).toContain('aria-label="1 document"');
    expect(html).toContain('aria-label="0 documents"');
    expect(html).toContain("Ask in chat");
    expect(html).toContain('aria-label="Delete Vendor contracts"');
    expect(html.match(/Ask in chat/g)).toHaveLength(1);
  });

  test("the create form shows when asked for", () => {
    const html = renderToStaticMarkup(
      <KbCollections
        kbs={[]}
        selectedId={null}
        busy={false}
        onSelect={noop}
        onCreate={asyncFalse}
        onDelete={noop}
        defaultCreating
      />,
    );
    expect(html).toContain('aria-label="New knowledge base"');
    expect(html).not.toContain("No knowledge bases yet");
  });
});

describe("documents", () => {
  test("ingest posts the document and bumps the KB count; delete reverses both", async () => {
    const { api, seen } = mockApi((req) =>
      req.method === "DELETE" ? new Response(null, { status: 204 }) : json(DOC, 201),
    );
    const draft = {
      title: " Finance policy 2025 ",
      filename: "finance-policy.md",
      sourceType: "markdown",
      pageCount: "12",
      contentText: DOC.contentText,
    };
    const added = await addDocument(api, { ...KB, documentCount: 0 }, [], draft);
    expect(added?.docs).toEqual([DOC]);
    expect(added?.kb.documentCount).toBe(1);
    const removed = await removeDocument(api, added?.kb ?? KB, added?.docs ?? [], DOC.id);
    expect(removed).toEqual({ docs: [], kb: { ...KB, documentCount: 0 } });
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      [
        "POST",
        `/v1/kb/${KB.id}/documents`,
        {
          title: "Finance policy 2025",
          contentText: DOC.contentText,
          sourceType: "markdown",
          pageCount: 12,
          filename: "finance-policy.md",
        },
      ],
      ["DELETE", `/v1/kb/${KB.id}/documents/${DOC.id}`, null],
    ]);
  });

  test("an empty draft is not ingestible and makes no request", async () => {
    const { api, seen } = mockApi(() => json(DOC, 201));
    expect(documentRequest(EMPTY_DOC_DRAFT)).toBeNull();
    expect(await addDocument(api, KB, [], EMPTY_DOC_DRAFT)).toBeNull();
    expect(seen).toHaveLength(0);
  });

  test("an uploaded file becomes a draft with title and source type from its name", async () => {
    const draft = await draftFromFile({
      name: "vendor_msa-2025.md",
      text: async () => "# MSA\nNet 30.",
    });
    expect(draft).toEqual({
      title: "vendor msa 2025",
      filename: "vendor_msa-2025.md",
      sourceType: "markdown",
      pageCount: "1",
      contentText: "# MSA\nNet 30.",
    });
    // Only the server's pasted-text types are offered; anything not markdown is a document.
    expect((await draftFromFile({ name: "rows.csv", text: async () => "a,b" })).sourceType).toBe(
      "document",
    );
  });

  test("a ready document says that its last reindex failed and keeps its snippet", () => {
    const errorMessage = "Reindexing failed, and the earlier version is still in use.";
    const row = (doc: KbDocumentDto) =>
      renderToStaticMarkup(<DocumentRows docs={[doc]} busy={false} onDelete={noop} />);
    const html = row({ ...DOC, errorMessage });
    expect(html).toContain("Ready");
    expect(html).toContain(errorMessage);
    expect(html).toContain("Payment terms longer than 30 days");
    expect(row(DOC)).not.toContain("kb-doc__error");
  });

  test("rows show title, filename, source, pages, status and snippet", () => {
    const failed = { ...DOC, id: "d2", status: "failed", errorMessage: "Couldn't parse page 3" };
    const html = renderToStaticMarkup(
      <DocumentRows
        docs={[DOC, failed, { ...DOC, id: "d3", status: "indexing" }]}
        busy={false}
        onDelete={noop}
      />,
    );
    expect(html).toContain("finance-policy.md");
    expect(html).toContain("markdown");
    expect(html).toContain("12 pages");
    expect(html).toContain("Ready");
    expect(html).toContain("Indexing");
    expect(html).toContain("Failed");
    expect(html).toContain("Couldn&#x27;t parse page 3");
    expect(html).toContain("Payment terms longer than 30 days");
    expect(statusOf("weird").tone).toBe("neutral");
  });

  test("the add panel offers paste and upload, with a file input in upload mode", () => {
    const paste = renderToStaticMarkup(<AddDocumentPanel busy={false} onAdd={asyncFalse} />);
    expect(paste).toContain("Paste text");
    expect(paste).not.toContain('type="file"');
    const upload = renderToStaticMarkup(
      <AddDocumentPanel busy={false} onAdd={asyncFalse} defaultMode="upload" />,
    );
    expect(upload).toContain('type="file"');
    expect(upload).toContain(".md");
  });
});

describe("search & citation test", () => {
  test("searches the selected KB and ranks hits by score", async () => {
    const hits = [hit({ index: 1, score: 0.2 }), hit({ index: 2, score: 0.9, page: 4 })];
    const { api, seen } = mockApi(() => json({ hits }));
    const ranked = await searchPassages(api, "  90 day terms ", [KB.id]);
    expect(ranked.map((h) => h.index)).toEqual([2, 1]);
    expect(seen[0]?.body).toEqual({ query: "90 day terms", kbIds: [KB.id] });
  });

  test("blank queries skip the request; server errors surface", async () => {
    const { api, seen } = mockApi(() => errorEnvelope(500, "internal", "Search failed."));
    expect(await searchPassages(api, "  ")).toEqual([]);
    expect(seen).toHaveLength(0);
    await expect(searchPassages(api, "terms")).rejects.toThrow("Search failed.");
  });

  test("renders live hits with page badge, score and quoted passage", () => {
    const html = renderToStaticMarkup(
      <KbSearchBar
        state={{ query: "90 days", status: "done", hits: [hit()], message: null }}
        onQueryChange={noop}
        onSearch={noop}
        onOpen={noop}
      />,
    );
    expect(html).toContain("p.11");
    expect(html).toContain("0.42");
    expect(html).toContain("<q");
    expect(html).toContain("government buyers only");
    const none = renderToStaticMarkup(
      <KbSearchBar
        state={{ query: "zzz", status: "done", hits: [], message: null }}
        onQueryChange={noop}
        onSearch={noop}
      />,
    );
    expect(none).toContain("No passages matched");
  });
});
