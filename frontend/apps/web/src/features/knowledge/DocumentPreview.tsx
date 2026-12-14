import type {
  KbDocumentDto,
  RemoteContentResponse,
  RemoteTableDto,
  RemoteTableQueryResult,
} from "@rantai/api-client";
import { Button, Icon, SelectMenu } from "@rantai/ui";
import { type ReactNode, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import "../../styles/markdown.css";
import { MarkdownBody } from "../workspace/MarkdownBody";
import { Pending } from "./Pending";
import { ResultGrid } from "./TablesPane";
import { LOADING, type Load, READ_MAX_CHARS, load, tableTitle } from "./inspector";
import { extensionOf, fileKind, fileLabel } from "./kbFiles";
import { useFileUrl } from "./useDocumentPreview";

const SHEET_ROWS = 200;

/** The whole extracted text, read a part at a time. */
export function useFullText(api: RantaiApi, doc: KbDocumentDto, enabled: boolean) {
  const own = doc.contentText.trim() ? doc.contentText : null;
  const [state, setState] = useState<Load<RemoteContentResponse>>(LOADING);
  const [loadingMore, setLoadingMore] = useState(false);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new job means new text.
  useEffect(() => {
    if (!enabled || own) return;
    let alive = true;
    setState(LOADING);
    void load(() => api.getKbDocumentContent(doc.kbId, doc.id, { maxChars: READ_MAX_CHARS })).then(
      (next) => {
        if (alive) setState(next);
      },
    );
    return () => {
      alive = false;
    };
  }, [api, doc.kbId, doc.id, doc.ingestJobId, doc.status, enabled, own]);

  const text: Load<RemoteContentResponse> = own ? { kind: "ready", data: { text: own } } : state;
  const cursor = text.kind === "ready" ? (text.data.nextCursor ?? null) : null;
  const loadMore = () => {
    if (!cursor || loadingMore) return;
    setLoadingMore(true);
    void load(() =>
      api.getKbDocumentContent(doc.kbId, doc.id, { cursor, maxChars: READ_MAX_CHARS }),
    )
      .then((next) =>
        setState((cur) =>
          cur.kind === "ready" && next.kind === "ready"
            ? {
                kind: "ready",
                data: { ...next.data, text: `${cur.data.text ?? ""}${next.data.text ?? ""}` },
              }
            : cur,
        ),
      )
      .finally(() => setLoadingMore(false));
  };
  return { text, hasMore: Boolean(cursor), loadingMore, loadMore };
}

function TextPreview({
  api,
  doc,
  formatted,
  note,
}: {
  api: RantaiApi;
  doc: KbDocumentDto;
  /** Lay markdown out instead of showing its characters. */
  formatted: boolean;
  note?: ReactNode;
}) {
  const { text, hasMore, loadingMore, loadMore } = useFullText(api, doc, true);
  if (text.kind !== "ready") return <Pending state={text} what="document" />;
  const body = text.data.text?.trim() ?? "";
  return (
    <>
      {note ? <p className="kb-note">{note}</p> : null}
      <article className="kbv-page">
        {!body ? (
          <p className="kb-note">
            {doc.status === "indexing"
              ? "The text appears here when indexing is done."
              : "No text in this document."}
          </p>
        ) : formatted ? (
          <MarkdownBody source={body} />
        ) : (
          <pre className="kbv-plain">{body}</pre>
        )}
        {hasMore ? (
          <Button size="sm" variant="secondary" disabled={loadingMore} onClick={loadMore}>
            {loadingMore ? "Loading…" : "Load more"}
          </Button>
        ) : null}
      </article>
    </>
  );
}

function PdfPreview({ url, title, page }: { url: string; title: string; page: number }) {
  return (
    <div className="kbv-pdf">
      {/* The viewer reads the page from the address only when it opens, hence the key. */}
      <iframe key={page} src={`${url}#page=${page}`} title={`${title}, page ${page}`} />
      {/* Phones have no PDF viewer inside a page. */}
      <a className="kbv-pdf__open" href={url} target="_blank" rel="noreferrer">
        Open in a new tab
        <Icon name="external" size={13} />
      </a>
    </div>
  );
}

function rowsShown(result: RemoteTableQueryResult): string {
  const shown = result.rows?.length ?? 0;
  const all = result.rows_matched ?? shown;
  return all > shown
    ? `First ${shown.toLocaleString()} of ${all.toLocaleString()} rows. Download the file to see them all.`
    : `${shown.toLocaleString()} ${shown === 1 ? "row" : "rows"}`;
}

/** A spreadsheet as a grid, one sheet at a time. */
function SheetPreview({
  api,
  doc,
  tables,
}: {
  api: RantaiApi;
  doc: KbDocumentDto;
  tables: readonly RemoteTableDto[];
}) {
  const [activeId, setActiveId] = useState(tables[0]?.id ?? "");
  const [rows, setRows] = useState<Load<RemoteTableQueryResult>>(LOADING);
  useEffect(() => {
    if (!activeId) return;
    let alive = true;
    setRows(LOADING);
    void load(() => api.queryKbTable(doc.kbId, activeId, { query: { limit: SHEET_ROWS } })).then(
      (next) => {
        if (alive) setRows(next);
      },
    );
    return () => {
      alive = false;
    };
  }, [api, doc.kbId, activeId]);
  return (
    <div className="kbv-sheet">
      {tables.length > 1 ? (
        <SelectMenu
          className="kbv-sheet__pick"
          ariaLabel="Sheet"
          value={activeId}
          options={tables.map((t, i) => ({ value: t.id, label: tableTitle(t, i) }))}
          onChange={setActiveId}
        />
      ) : null}
      {rows.kind === "ready" ? (
        <>
          <ResultGrid result={rows.data} />
          <p className="kb-note">{rowsShown(rows.data)}</p>
        </>
      ) : (
        <Pending state={rows} what="rows" />
      )}
    </div>
  );
}

/** The document the way its reader knows it: the real file where the browser can draw it. */
export function DocumentPreview({
  api,
  doc,
  tables,
  page,
}: {
  api: RantaiApi;
  doc: KbDocumentDto;
  tables: Load<RemoteTableDto[]>;
  /** 1-based page a PDF opens on. */
  page: number;
}) {
  const kind = fileKind(doc);
  const isPdf = kind === "pdf";
  const drawn = isPdf || kind === "image";
  const file = useFileUrl(api, doc, drawn, isPdf ? "application/pdf" : undefined);

  if (drawn && !file.failed) {
    if (!file.url) return <p className="kb-note">Loading file…</p>;
    if (isPdf) return <PdfPreview url={file.url} title={doc.title} page={page} />;
    return (
      <div className="kbv-image">
        <img src={file.url} alt={doc.title} />
      </div>
    );
  }
  if (kind === "sheet") {
    if (tables.kind === "loading" || tables.kind === "idle") {
      return <Pending state={tables} what="rows" />;
    }
    if (tables.kind === "ready" && tables.data.length > 0) {
      return <SheetPreview api={api} doc={doc} tables={tables.data} />;
    }
  }
  const note = drawn
    ? "The original file isn't available. This is its text."
    : kind === "office"
      ? `This is the text of the ${fileLabel(doc)} file. Download it to see the layout.`
      : null;
  // Extraction writes markdown for files it converts; a real .txt or .json is shown as it is.
  const formatted = kind !== "text" && extensionOf(doc.filename) !== "csv";
  return <TextPreview api={api} doc={doc} formatted={formatted} note={note} />;
}
