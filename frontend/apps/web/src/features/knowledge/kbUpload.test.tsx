import { describe, expect, test } from "bun:test";
import type { KbDocumentDto, KbDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { AddDocumentPanel, VersioningFields } from "./AddDocumentPanel";
import { DocumentList } from "./DocumentCards";
import {
  EMPTY_VERSION_DRAFT,
  FileTooLargeError,
  acceptFor,
  bytesToBase64,
  formatBytes,
  jobLabel,
  jobSettled,
  retryDocument,
  uploadDocument,
  uploadRequest,
  versionPill,
} from "./kbUpload";
import { EMPTY_DOC_DRAFT, SOURCE_TYPES, addDocument } from "./knowledge";

const KB: KbDto = {
  id: "0193b5c2-0000-7000-8000-00000000a001",
  name: "Regulations",
  description: "",
  documentCount: 2,
  externalKbId: "",
  createdAt: "2026-11-28T08:30:00.000Z",
};

const DOC: KbDocumentDto = {
  id: "0193b5c2-0000-7000-8000-00000000d001",
  kbId: KB.id,
  title: "POJK 22 2023",
  filename: "pojk-22-2023.pdf",
  sourceType: "document",
  pageCount: 48,
  status: "indexing",
  contentText: "",
  ingestJobId: "job-1",
  createdAt: "2026-11-28T08:30:00.000Z",
};

const VERSION = {
  docKey: " pojk-22 ",
  version: "2026.1",
  effectiveFrom: "2026-01-01",
  effectiveTo: "",
};

/** `%PDF-` then every byte value, so a text-only read would visibly corrupt it. */
const PDF_BYTES = new Uint8Array([
  0x25,
  0x50,
  0x44,
  0x46,
  0x2d,
  ...Array.from({ length: 256 }, (_, i) => i),
]);

function fileOf(bytes: Uint8Array, name = "pojk-22-2023.pdf") {
  return { name, size: bytes.byteLength, arrayBuffer: async () => bytes.slice().buffer };
}

const noop = () => undefined;
const asyncFalse = async () => false;

describe("binary upload", () => {
  test("bytes encode to the same base64 as Node, past the chunk boundary too", () => {
    expect(bytesToBase64(PDF_BYTES)).toBe(Buffer.from(PDF_BYTES).toString("base64"));
    const big = new Uint8Array(100_003).map((_, i) => (i * 31) % 256);
    expect(bytesToBase64(big)).toBe(Buffer.from(big).toString("base64"));
  });

  test("the request builder trims, drops blanks and sends dates as RFC 3339", () => {
    expect(uploadRequest("a.pdf", "QUJD", "  ", EMPTY_VERSION_DRAFT)).toEqual({
      filename: "a.pdf",
      dataBase64: "QUJD",
    });
    expect(uploadRequest("a.pdf", "QUJD", " POJK 22 ", VERSION)).toEqual({
      filename: "a.pdf",
      dataBase64: "QUJD",
      title: "POJK 22",
      docKey: "pojk-22",
      version: "2026.1",
      effectiveFrom: "2026-01-01T00:00:00Z",
    });
  });

  test("upload posts the file's exact bytes and puts the new document first", async () => {
    const { api, seen } = mockApi(() => json(DOC, 201));
    const out = await uploadDocument(api, KB, [], fileOf(PDF_BYTES), "", VERSION, 1024);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([`POST /v1/kb/${KB.id}/upload`]);
    const body = seen[0]?.body as { dataBase64: string; filename: string; version: string };
    expect(new Uint8Array(Buffer.from(body.dataBase64, "base64"))).toEqual(PDF_BYTES);
    expect(body.filename).toBe("pojk-22-2023.pdf");
    expect(body.version).toBe("2026.1");
    expect(out.docs[0]?.id).toBe(DOC.id);
    expect(out.kb.documentCount).toBe(3);
  });

  test("a file over the engine's limit is refused before any request", async () => {
    const { api, seen } = mockApi(() => json(DOC, 201));
    await expect(uploadDocument(api, KB, [], fileOf(PDF_BYTES), "", VERSION, 100)).rejects.toThrow(
      FileTooLargeError,
    );
    expect(seen).toHaveLength(0);
  });

  test("pasted text carries the same version metadata as docVersion", async () => {
    const { api, seen } = mockApi(() => json({ ...DOC, status: "ready" }, 201));
    const draft = { ...EMPTY_DOC_DRAFT, title: "Note", contentText: "Net 30." };
    await addDocument(api, KB, [], draft, VERSION);
    expect(seen[0]?.body).toEqual({
      title: "Note",
      contentText: "Net 30.",
      sourceType: "document",
      pageCount: 1,
      docKey: "pojk-22",
      docVersion: "2026.1",
      effectiveFrom: "2026-01-01T00:00:00Z",
    });
  });

  test("accept follows the engine's extensions, with a text-and-office fallback", () => {
    expect(acceptFor({ extensions: ["pdf", ".xlsx", "hwp"] })).toBe(".pdf,.xlsx,.hwp");
    expect(acceptFor(null)).toContain(".md");
    expect(acceptFor({ extensions: [] })).toContain(".pdf");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(2_621_440)).toBe("2.5 MB");
    expect(formatBytes(50 * 1024 * 1024)).toBe("50 MB");
  });
});

describe("ingest jobs", () => {
  const job = { id: "job-1", status: "running", step: "chunking" };

  test("labels read step and percent from a fraction or a percentage", () => {
    expect(jobLabel({ ...job, progress: 0.66 })).toBe("chunking · 66%");
    expect(jobLabel({ ...job, progress: 66 })).toBe("chunking · 66%");
    expect(jobLabel({ ...job, step: null, stepCurrent: 1, stepTotal: 4 })).toBe("running · 25%");
    expect(jobLabel({ ...job, step: "ocr_pages" })).toBe("ocr pages");
  });

  test("a job settles on its own status or its document's", () => {
    expect(jobSettled({ job, documentStatus: "indexing" })).toBe(false);
    expect(jobSettled({ job, documentStatus: "ready" })).toBe(true);
    expect(jobSettled({ job: { ...job, status: "failed" }, documentStatus: "indexing" })).toBe(
      true,
    );
  });

  test("retry restarts the job and puts the row back to indexing under the new id", async () => {
    const failed = { ...DOC, status: "failed", errorMessage: "OCR timed out" };
    const { api, seen } = mockApi(() => json({ jobId: "job-2", status: "queued" }));
    const docs = await retryDocument(api, KB, [failed], failed);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      `POST /v1/kb/${KB.id}/jobs/job-1/retry`,
    ]);
    expect(docs[0]).toMatchObject({ status: "indexing", ingestJobId: "job-2", errorMessage: null });
  });

  test("rows show live progress, a Retry on failed jobs, and the version pill", () => {
    const failed = { ...DOC, id: "d2", status: "failed", errorMessage: "OCR timed out" };
    const versioned = { ...DOC, id: "d3", status: "ready", docVersion: "2026.1", contentText: "x" };
    const rows = (docs: KbDocumentDto[], canEdit = true) =>
      renderToStaticMarkup(
        <DocumentList
          docs={docs}
          busy={false}
          canEdit={canEdit}
          jobs={{ [DOC.id]: { id: "job-1", status: "running", step: "chunking", progress: 0.66 } }}
          onOpen={noop}
          onRetry={noop}
          onDownload={noop}
          onDelete={noop}
        />,
      );
    const html = rows([DOC, failed, versioned]);
    expect(html).toContain("chunking · 66%");
    expect(html).toContain("width:66%");
    expect(html).toContain("Retry");
    expect(html).toContain("OCR timed out");
    expect(html).toContain("v2026.1");
    expect(html).toContain("Actions for POJK 22 2023");
    // Without a job id there is nothing to retry, and a viewer may not.
    expect(rows([{ ...failed, ingestJobId: null }])).not.toContain("Retry");
    expect(rows([failed], false)).not.toContain("Retry");
    expect(versionPill("v3")).toBe("v3");
  });

  test("the upload panel takes any engine format and offers versioning", () => {
    const html = renderToStaticMarkup(
      <AddDocumentPanel
        busy={false}
        onAdd={asyncFalse}
        defaultMode="upload"
        accept=".pdf,.docx,.xlsx"
        formatCount={55}
        maxFileBytes={52_428_800}
      />,
    );
    expect(html).toContain('accept=".pdf,.docx,.xlsx"');
    expect(html).toContain("55 formats");
    expect(html).toContain("up to 50 MB");
    expect(html).toContain("Versioning (optional)");
    expect(html).not.toContain("Paste text or markdown");
    const paste = renderToStaticMarkup(
      <AddDocumentPanel busy={false} onAdd={asyncFalse} defaultMode="paste" defaultDetails />,
    );
    expect(paste).toContain('aria-label="Source type"');
    expect(paste).toContain("document");
    expect(paste).not.toContain("<select");
    expect([...SOURCE_TYPES]).toEqual(["document", "markdown", "web", "note"]);
    const open = renderToStaticMarkup(
      <VersioningFields value={EMPTY_VERSION_DRAFT} onChange={noop} defaultOpen />,
    );
    expect(open).toContain("Doc key");
    expect(open).toContain("Effective from");
    expect(open).toContain('type="date"');
  });
});
