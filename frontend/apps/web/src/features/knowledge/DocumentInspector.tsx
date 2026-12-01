import type {
  KbDocumentDto,
  RemoteContentResponse,
  RemoteSectionDto,
  RemoteStructureResponse,
  RemoteTableDto,
  RemoteTableQueryResult,
} from "@rantai/api-client";
import { Button, Modal, Segmented, cx } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import "../../styles/kbInspector.css";
import { DocumentVersionsPane } from "./DocumentVersionsPane";
import {
  LOADING,
  type Load,
  READ_MAX_CHARS,
  cellText,
  load,
  minLevelOf,
  pageRange,
  parseTableQuery,
  sectionDepth,
  tableColumns,
  tableRowCount,
  tableTitle,
} from "./inspector";
import { versionPill } from "./kbUpload";

type Tab = "outline" | "tables" | "versions";

/** Structural markers (`bab`, `pasal`, `ayat`) are worth a badge; a generic `heading` is not. */
const GENERIC_MARKERS = new Set(["heading", "section", "paragraph"]);

function Pending({ state, what }: { state: Load<unknown>; what: string }) {
  if (state.kind === "loading" || state.kind === "idle") {
    return <p className="kb-note">Loading {what}…</p>;
  }
  if (state.kind === "error") {
    return (
      <p className="kb-doc__error" role="alert">
        {state.message}
      </p>
    );
  }
  return null;
}

/** The Outline v2 tree: marker badge (`bab`, `pasal`), title and page range per section. */
export function OutlineTree({
  sections,
  activeId,
  onSelect,
}: {
  sections: readonly RemoteSectionDto[];
  activeId: string | null;
  onSelect: (sec: RemoteSectionDto) => void;
}) {
  const min = minLevelOf(sections);
  return (
    <ol className="kbi-outline" aria-label="Document outline">
      {sections.map((sec) => {
        const pages = pageRange(sec);
        return (
          <li key={sec.id} style={{ paddingLeft: `${sectionDepth(sec, min) * 14}px` }}>
            <button
              type="button"
              className={cx("kbi-sec", sec.id === activeId && "is-active")}
              aria-current={sec.id === activeId ? "true" : undefined}
              onClick={() => onSelect(sec)}
            >
              {sec.marker && !GENERIC_MARKERS.has(sec.marker) ? (
                <span className="kbi-sec__marker rai-mono">{sec.marker}</span>
              ) : null}
              <span className="kbi-sec__title">{sec.title || "Untitled section"}</span>
              {pages ? <span className="kbi-sec__pages rai-mono">{pages}</span> : null}
            </button>
          </li>
        );
      })}
    </ol>
  );
}

/** The exact text the agent would read for the selected section (or the whole document). */
export function Reader({
  content,
  heading,
  loadingMore = false,
  onLoadMore,
}: {
  content: Load<RemoteContentResponse>;
  heading: string;
  loadingMore?: boolean;
  onLoadMore?: () => void;
}) {
  if (content.kind !== "ready") return <Pending state={content} what="text" />;
  const text = content.data.text?.trim() ?? "";
  return (
    <article className="kbi-reader" aria-label="Section text">
      <h3 className="kbi-reader__head">{heading}</h3>
      {text ? <pre className="kbi-reader__text">{text}</pre> : <p className="kb-note">No text.</p>}
      {content.data.truncated ? (
        <div className="kbi-reader__more">
          <p className="kb-note">
            Showing {text.length.toLocaleString()} characters
            {content.data.nextCursor ? "." : ` (first ${READ_MAX_CHARS.toLocaleString()}).`}
          </p>
          {content.data.nextCursor && onLoadMore ? (
            <Button size="sm" variant="secondary" disabled={loadingMore} onClick={onLoadMore}>
              {loadingMore ? "Loading…" : "Load more text"}
            </Button>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}

export function OutlinePane({
  structure,
  content,
  activeId,
  onSelect,
  loadingMore = false,
  onLoadMore,
}: {
  structure: Load<RemoteStructureResponse>;
  content: Load<RemoteContentResponse>;
  activeId: string | null;
  onSelect: (sec: RemoteSectionDto) => void;
  loadingMore?: boolean;
  onLoadMore?: () => void;
}) {
  if (structure.kind !== "ready") return <Pending state={structure} what="outline" />;
  const sections = structure.data.sections ?? [];
  const active = sections.find((s) => s.id === activeId);
  const chars = structure.data.estimatedChars;
  return (
    <div className={cx("kbi-split", sections.length === 0 && "kbi-split--single")}>
      {sections.length > 0 ? (
        <nav className="kbi-split__nav">
          <span className="kb-eyebrow">
            {sections.length} {sections.length === 1 ? "section" : "sections"}
            {chars ? ` · ~${chars.toLocaleString()} chars` : ""}
          </span>
          <OutlineTree sections={sections} activeId={activeId} onSelect={onSelect} />
        </nav>
      ) : null}
      <div className="kbi-split__main">
        {sections.length === 0 ? (
          <p className="kb-note">No outline for this document; showing its full text.</p>
        ) : null}
        <Reader
          content={content}
          heading={active?.title ?? "Full document"}
          loadingMore={loadingMore}
          {...(onLoadMore ? { onLoadMore } : {})}
        />
      </div>
    </div>
  );
}

export function QueryResultTable({ result }: { result: RemoteTableQueryResult }) {
  const columns = result.columns ?? [];
  const rows = result.rows ?? [];
  const warnings = result.warnings ?? [];
  return (
    <div className="kbi-result">
      <div className="kbi-receipt" aria-label="Query receipt">
        <span>
          <b>{(result.rows_matched ?? rows.length).toLocaleString()}</b> rows matched
        </span>
        {result.excluded_derived_rows ? (
          <span>{result.excluded_derived_rows} derived rows excluded</span>
        ) : null}
        {result.suppressed_groups ? (
          <span>{result.suppressed_groups} groups suppressed</span>
        ) : null}
        {result.truncated ? <span>truncated</span> : null}
      </div>
      {warnings.map((w) => (
        <p key={w} className="kbi-warn">
          {w}
        </p>
      ))}
      {rows.length > 0 ? (
        <div className="kbi-grid-wrap">
          <table className="kbi-grid">
            <thead>
              <tr>
                {columns.map((c) => (
                  <th key={c}>{c}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map((row, r) => (
                <tr key={`r${r.toString()}`}>
                  {row.map((cell, c) => (
                    <td key={`c${c.toString()}`} className="rai-mono">
                      {cellText(cell)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : (
        <p className="kb-note">No rows.</p>
      )}
    </div>
  );
}

/** One extracted table: visual filter/sort builder plus optional raw JSON TableQuery runner. */
export function TableCard({
  table,
  index,
  result,
  onRun,
}: {
  table: RemoteTableDto;
  index: number;
  result: Load<RemoteTableQueryResult>;
  onRun: (query: Record<string, unknown>) => void;
}) {
  const [limit, setLimit] = useState("25");
  const [filterCol, setFilterCol] = useState("");
  const [filterOp, setFilterOp] = useState("=");
  const [filterVal, setFilterVal] = useState("");
  const [orderCol, setOrderCol] = useState("");
  const [orderDir, setOrderDir] = useState<"asc" | "desc">("asc");
  const [advanced, setAdvanced] = useState(false);
  const [raw, setRaw] = useState("");
  const [error, setError] = useState<string | null>(null);
  const columns = tableColumns(table);
  const rows = tableRowCount(table);

  const runVisual = () => {
    const parsedLimit = Math.min(500, Math.max(1, Number.parseInt(limit, 10) || 25));
    const q: Record<string, unknown> = { limit: parsedLimit };
    if (filterCol && filterVal.trim()) {
      const trimmed = filterVal.trim();
      const num = Number(trimmed);
      const val =
        trimmed !== "" && !Number.isNaN(num) && (filterOp === ">" || filterOp === "<")
          ? num
          : trimmed;
      q.filter = [{ column: filterCol, op: filterOp, value: val }];
    }
    if (orderCol) {
      q.order_by = [{ column: orderCol, direction: orderDir }];
    }
    setError(null);
    onRun(q);
  };

  return (
    <section className="kbi-table" aria-label={tableTitle(table, index)}>
      <header className="kbi-table__head">
        <span className="kbi-table__title">{tableTitle(table, index)}</span>
        <span className="kb-panel__count">
          {columns.length} columns{rows !== null ? ` · ${rows.toLocaleString()} rows` : ""}
        </span>
      </header>
      <ul className="kbi-cols" aria-label="Columns">
        {columns.map((c) => (
          <li key={c.name} className="kbi-col">
            <span>{c.name}</span>
            {c.type ? <span className="kbi-col__type rai-mono">{c.type}</span> : null}
          </li>
        ))}
      </ul>
      <form
        className="kbi-query"
        onSubmit={(event) => {
          event.preventDefault();
          if (advanced) {
            const parsed = parseTableQuery(Number.parseInt(limit, 10), raw);
            setError(parsed.ok ? null : parsed.error);
            if (parsed.ok) onRun(parsed.query);
          } else {
            runVisual();
          }
        }}
      >
        {advanced ? (
          <label className="field kbi-query__raw">
            <span className="field__label">Filter / aggregate (JSON, optional)</span>
            <textarea
              className="field__area kb-add__text"
              rows={2}
              value={raw}
              placeholder='{ "filter": [{ "column": "quarter", "op": "=", "value": "Q4" }] }'
              onChange={(e) => setRaw(e.target.value)}
            />
          </label>
        ) : (
          <div className="kbi-builder">
            <select
              className="field__input"
              aria-label="Filter column"
              value={filterCol}
              onChange={(e) => setFilterCol(e.target.value)}
            >
              <option value="">All rows (no filter)</option>
              {columns.map((c) => (
                <option key={c.name} value={c.name}>
                  {c.name}
                </option>
              ))}
            </select>
            {filterCol ? (
              <>
                <select
                  className="field__input"
                  aria-label="Filter operator"
                  value={filterOp}
                  onChange={(e) => setFilterOp(e.target.value)}
                >
                  <option value="=">=</option>
                  <option value="!=">!=</option>
                  <option value="contains">contains</option>
                  <option value=">">&gt;</option>
                  <option value="<">&lt;</option>
                </select>
                <input
                  className="field__input"
                  aria-label="Filter value"
                  placeholder="Value…"
                  value={filterVal}
                  onChange={(e) => setFilterVal(e.target.value)}
                />
              </>
            ) : null}
            <select
              className="field__input"
              aria-label="Sort column"
              value={orderCol}
              onChange={(e) => setOrderCol(e.target.value)}
            >
              <option value="">Default order</option>
              {columns.map((c) => (
                <option key={c.name} value={c.name}>
                  Sort: {c.name}
                </option>
              ))}
            </select>
            {orderCol ? (
              <select
                className="field__input"
                aria-label="Sort direction"
                value={orderDir}
                onChange={(e) => setOrderDir(e.target.value as "asc" | "desc")}
              >
                <option value="asc">Asc</option>
                <option value="desc">Desc</option>
              </select>
            ) : null}
          </div>
        )}
        <label className="field kbi-query__limit">
          <span className="field__label">Rows</span>
          <input
            className="field__input"
            type="number"
            min={1}
            max={500}
            value={limit}
            onChange={(e) => setLimit(e.target.value)}
          />
        </label>
        <Button type="submit" size="sm" variant="secondary" disabled={result.kind === "loading"}>
          {result.kind === "loading" ? "Running…" : "Run query"}
        </Button>
        <Button type="button" size="sm" variant="ghost" onClick={() => setAdvanced((v) => !v)}>
          {advanced ? "Visual builder" : "Advanced JSON"}
        </Button>
      </form>
      {error ? <p className="kb-doc__error">{error}</p> : null}
      {result.kind === "ready" ? <QueryResultTable result={result.data} /> : null}
      {result.kind === "error" ? <Pending state={result} what="rows" /> : null}
    </section>
  );
}

export function TablesPane({
  tables,
  results,
  onRun,
}: {
  tables: Load<RemoteTableDto[]>;
  results: Readonly<Record<string, Load<RemoteTableQueryResult>>>;
  onRun: (table: RemoteTableDto, query: Record<string, unknown>) => void;
}) {
  if (tables.kind !== "ready") return <Pending state={tables} what="tables" />;
  if (tables.data.length === 0) {
    return <p className="kb-note">No tables were extracted from this document.</p>;
  }
  return (
    <div className="kbi-tables">
      {tables.data.map((t, i) => (
        <TableCard
          key={t.id}
          table={t}
          index={i}
          result={results[t.id] ?? { kind: "idle" }}
          onRun={(q) => onRun(t, q)}
        />
      ))}
    </div>
  );
}

/** Opens one document the way the agent sees it: its outline, exact section text, and tables. */
export function DocumentInspector({
  api,
  kbId,
  doc,
  onClose,
  defaultTab = "outline",
}: {
  api: RantaiApi;
  kbId: string;
  doc: KbDocumentDto;
  onClose: () => void;
  defaultTab?: Tab;
}) {
  const [tab, setTab] = useState<Tab>(defaultTab);
  const [structure, setStructure] = useState<Load<RemoteStructureResponse>>(LOADING);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [content, setContent] = useState<Load<RemoteContentResponse>>({ kind: "idle" });
  const [loadingMore, setLoadingMore] = useState(false);
  const [tables, setTables] = useState<Load<RemoteTableDto[]>>({ kind: "idle" });
  const [results, setResults] = useState<Record<string, Load<RemoteTableQueryResult>>>({});
  const readSeq = useRef(0);

  const read = (sectionId: string | null) => {
    const seq = ++readSeq.current;
    setActiveId(sectionId);
    setContent(LOADING);
    void load(() =>
      api.getKbDocumentContent(kbId, doc.id, {
        ...(sectionId ? { section: sectionId } : {}),
        maxChars: READ_MAX_CHARS,
      }),
    ).then((res) => {
      if (readSeq.current === seq) setContent(res);
    });
  };

  const loadMoreContent = () => {
    if (content.kind !== "ready" || !content.data.nextCursor || loadingMore) return;
    const seq = readSeq.current;
    const cursor = content.data.nextCursor;
    setLoadingMore(true);
    void load(() =>
      api.getKbDocumentContent(kbId, doc.id, {
        ...(activeId ? { section: activeId } : {}),
        cursor,
        maxChars: READ_MAX_CHARS,
      }),
    )
      .then((next) => {
        if (readSeq.current !== seq || next.kind !== "ready") return;
        setContent((cur) =>
          cur.kind === "ready"
            ? {
                kind: "ready",
                data: {
                  ...next.data,
                  text: `${cur.data.text ?? ""}${next.data.text ?? ""}`,
                },
              }
            : next,
        );
      })
      .finally(() => setLoadingMore(false));
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: loads once per opened document.
  useEffect(() => {
    let alive = true;
    void load(() => api.getKbDocumentStructure(kbId, doc.id)).then((s) => {
      if (!alive) return;
      setStructure(s);
      const first = s.kind === "ready" ? (s.data.sections?.[0]?.id ?? null) : null;
      if (s.kind === "ready") read(first);
    });
    return () => {
      alive = false;
    };
  }, [api, kbId, doc.id]);

  useEffect(() => {
    if (tab !== "tables" || tables.kind !== "idle") return;
    setTables(LOADING);
    void load(() => api.listKbDocumentTables(kbId, doc.id).then((r) => r.tables)).then(setTables);
  }, [api, kbId, doc.id, tab, tables.kind]);

  const run = (table: RemoteTableDto, query: Record<string, unknown>) => {
    setResults((r) => ({ ...r, [table.id]: LOADING }));
    void load(() => api.queryKbTable(kbId, table.id, { query })).then((res) =>
      setResults((r) => ({ ...r, [table.id]: res })),
    );
  };

  const version = versionPill(doc.docVersion);
  return (
    <Modal
      open
      size="lg"
      onClose={onClose}
      className="kbi"
      title={
        <span className="kbi__title">
          {doc.title}
          {version ? <span className="kb-doc__version rai-mono">{version}</span> : null}
        </span>
      }
    >
      <div className="kbi__bar">
        <span className="kb-doc__file rai-mono">
          {doc.filename !== doc.title ? doc.filename : ""}
        </span>
        <Segmented
          label="Inspector view"
          value={tab}
          onChange={setTab}
          options={[
            { value: "outline", label: "Outline & reader" },
            { value: "tables", label: "Tables" },
            { value: "versions", label: "Versions" },
          ]}
        />
      </div>
      {tab === "outline" ? (
        <OutlinePane
          structure={structure}
          content={content}
          activeId={activeId}
          onSelect={(sec) => read(sec.id)}
          loadingMore={loadingMore}
          onLoadMore={loadMoreContent}
        />
      ) : tab === "tables" ? (
        <TablesPane tables={tables} results={results} onRun={run} />
      ) : (
        <DocumentVersionsPane api={api} kbId={kbId} doc={doc} />
      )}
    </Modal>
  );
}
