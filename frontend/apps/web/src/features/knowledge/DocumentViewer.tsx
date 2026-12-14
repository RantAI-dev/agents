import type {
  KbCapabilitiesDto,
  KbDocumentDto,
  KbDto,
  RemoteContentResponse,
  RemoteStructureResponse,
  RemoteTableDto,
  RemoteTableQueryResult,
} from "@rantai/api-client";
import { Button, Icon, type TabItem, Tabs } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import "../../styles/kbViewer.css";
import { JobProgress } from "./DocumentCards";
import { DocumentPreview } from "./DocumentPreview";
import { DocumentVersionsPane } from "./DocumentVersionsPane";
import { OutlinePane } from "./OutlinePane";
import { TablesPane } from "./TablesPane";
import { LOADING, type Load, READ_MAX_CHARS, load } from "./inspector";
import { documentFacts, fileKind } from "./kbFiles";
import { type JobView, versionPill } from "./kbUpload";

export type ViewerMode = "preview" | "text" | "tables" | "versions";

/** The outline with the exact text an agent reads for the chosen section. */
function TextMode({
  api,
  doc,
  onOpenPage,
}: {
  api: RantaiApi;
  doc: KbDocumentDto;
  onOpenPage?: ((page: number) => void) | undefined;
}) {
  const [structure, setStructure] = useState<Load<RemoteStructureResponse>>(LOADING);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [content, setContent] = useState<Load<RemoteContentResponse>>({ kind: "idle" });
  const [loadingMore, setLoadingMore] = useState(false);
  const readSeq = useRef(0);

  const read = (sectionId: string | null) => {
    const seq = ++readSeq.current;
    setActiveId(sectionId);
    setContent(LOADING);
    void load(() =>
      api.getKbDocumentContent(doc.kbId, doc.id, {
        ...(sectionId ? { section: sectionId } : {}),
        maxChars: READ_MAX_CHARS,
      }),
    ).then((res) => {
      if (readSeq.current === seq) setContent(res);
    });
  };

  const loadMore = () => {
    if (content.kind !== "ready" || !content.data.nextCursor || loadingMore) return;
    const seq = readSeq.current;
    // The cursor alone: it already ends where the section does.
    const cursor = content.data.nextCursor;
    setLoadingMore(true);
    void load(() =>
      api.getKbDocumentContent(doc.kbId, doc.id, { cursor, maxChars: READ_MAX_CHARS }),
    )
      .then((next) => {
        if (readSeq.current !== seq || next.kind !== "ready") return;
        setContent((cur) =>
          cur.kind === "ready"
            ? {
                kind: "ready",
                data: { ...next.data, text: `${cur.data.text ?? ""}${next.data.text ?? ""}` },
              }
            : next,
        );
      })
      .finally(() => setLoadingMore(false));
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new job means a new outline.
  useEffect(() => {
    let alive = true;
    setStructure(LOADING);
    void load(() => api.getKbDocumentStructure(doc.kbId, doc.id)).then((s) => {
      if (!alive) return;
      setStructure(s);
      if (s.kind === "ready") read(s.data.sections?.[0]?.id ?? null);
    });
    return () => {
      alive = false;
      readSeq.current += 1;
    };
  }, [api, doc.kbId, doc.id, doc.ingestJobId, doc.status]);

  return (
    <OutlinePane
      structure={structure}
      content={content}
      activeId={activeId}
      onSelect={(sec) => read(sec.id)}
      loadingMore={loadingMore}
      onLoadMore={loadMore}
      onOpenPage={onOpenPage}
    />
  );
}

export interface DocumentViewerProps {
  api: RantaiApi;
  kb: KbDto;
  doc: KbDocumentDto;
  caps: KbCapabilitiesDto | null;
  job?: JobView | undefined;
  busy: boolean;
  error?: string | null;
  onBack: () => void;
  onDownload: () => void;
  onDelete: () => void;
  onRetry: () => void;
  /** The document after a reindex; the library polls its new job. */
  onChanged: (doc: KbDocumentDto) => void;
  defaultMode?: ViewerMode;
}

/** One document on its own page: the file itself, its text, its tables and its versions. */
export function DocumentViewer({
  api,
  kb,
  doc,
  caps,
  job,
  busy,
  error = null,
  onBack,
  onDownload,
  onDelete,
  onRetry,
  onChanged,
  defaultMode = "preview",
}: DocumentViewerProps) {
  const [mode, setMode] = useState<ViewerMode>(defaultMode);
  const [page, setPage] = useState(1);
  const [tables, setTables] = useState<Load<RemoteTableDto[]>>(LOADING);
  const [results, setResults] = useState<Record<string, Load<RemoteTableQueryResult>>>({});
  const withTables = caps?.supportsTables === true;
  const heading = useRef<HTMLHeadingElement>(null);

  // Keyboard and screen reader users land on the new page, not back at the top of the app.
  useEffect(() => heading.current?.focus({ preventScroll: true }), []);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new job means new tables.
  useEffect(() => {
    if (!withTables) {
      setTables({ kind: "ready", data: [] });
      return;
    }
    let alive = true;
    setTables(LOADING);
    setResults({});
    void load(() => api.listKbDocumentTables(doc.kbId, doc.id).then((r) => r.tables)).then((t) => {
      if (alive) setTables(t);
    });
    return () => {
      alive = false;
    };
  }, [api, doc.kbId, doc.id, doc.ingestJobId, doc.status, withTables]);

  const runQuery = (table: RemoteTableDto, query: Record<string, unknown>) => {
    setResults((r) => ({ ...r, [table.id]: LOADING }));
    void load(() => api.queryKbTable(doc.kbId, table.id, { query })).then((res) =>
      setResults((r) => ({ ...r, [table.id]: res })),
    );
  };

  const tableCount = tables.kind === "ready" ? tables.data.length : 0;
  const modes: TabItem<ViewerMode>[] = [
    { id: "preview", label: "Preview" },
    { id: "text", label: "Text" },
    ...(tableCount > 0 ? [{ id: "tables" as const, label: "Tables", count: tableCount }] : []),
    { id: "versions", label: "Versions" },
  ];
  const version = versionPill(doc.docVersion);
  const canEdit = kb.canEdit !== false;

  return (
    <section className="kbv" aria-label={doc.title}>
      <button type="button" className="kbv__back" onClick={onBack}>
        <Icon name="chevron-left" size={15} />
        {kb.name}
      </button>
      <header className="kbv__head">
        <div className="kbv__name">
          <h2 ref={heading} tabIndex={-1} className="kbv__title">
            {doc.title}
          </h2>
          <p className="kb-item__facts">
            {documentFacts(doc).join(" · ")}
            {version ? <span className="kb-doc__version rai-mono">{version}</span> : null}
            {doc.filename !== doc.title ? <span className="kbv__file">{doc.filename}</span> : null}
          </p>
        </div>
        <div className="kbv__acts">
          {canEdit ? (
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              icon={<Icon name="trash" size={14} />}
              onClick={onDelete}
            >
              Delete
            </Button>
          ) : null}
          <Button
            size="sm"
            variant="secondary"
            icon={<Icon name="download" size={14} />}
            onClick={onDownload}
          >
            Download
          </Button>
        </div>
      </header>
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      {doc.status === "indexing" ? <JobProgress job={job} /> : null}
      {doc.status !== "indexing" && doc.errorMessage ? (
        <div className="kb-callout is-danger">
          <Icon name="alert" size={15} />
          <p>{doc.errorMessage}</p>
          {canEdit && doc.status === "failed" && doc.ingestJobId ? (
            <Button size="sm" variant="secondary" disabled={busy} onClick={onRetry}>
              Retry
            </Button>
          ) : null}
        </div>
      ) : null}
      <Tabs label="Document view" items={modes} value={mode} onChange={setMode}>
        {mode === "preview" ? (
          <DocumentPreview api={api} doc={doc} tables={tables} page={page} />
        ) : mode === "text" ? (
          <TextMode
            api={api}
            doc={doc}
            onOpenPage={
              fileKind(doc) === "pdf"
                ? (p) => {
                    setPage(p);
                    setMode("preview");
                  }
                : undefined
            }
          />
        ) : mode === "tables" ? (
          <TablesPane tables={tables} results={results} onRun={runQuery} />
        ) : (
          <DocumentVersionsPane api={api} kbId={doc.kbId} doc={doc} onChanged={onChanged} />
        )}
      </Tabs>
    </section>
  );
}
