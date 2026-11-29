import type {
  KbDocumentDto,
  RemoteContentResponse,
  RemoteSectionDto,
  RemoteStructureResponse,
  RemoteTableDto,
  RemoteTableQueryResult,
} from "@rantai/api-client";
import { Button, Modal, Segmented, cx } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import "../../styles/kbInspector.css";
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

type Tab = "outline" | "tables";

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
}: {
  content: Load<RemoteContentResponse>;
  heading: string;
}) {
  if (content.kind !== "ready") return <Pending state={content} what="text" />;
  const text = content.data.text?.trim() ?? "";
  return (
    <article className="kbi-reader" aria-label="Section text">
      <h3 className="kbi-reader__head">{heading}</h3>
      {text ? <pre className="kbi-reader__text">{text}</pre> : <p className="kb-note">No text.</p>}
      {content.data.truncated ? (
        <p className="kb-note">Showing the first {READ_MAX_CHARS.toLocaleString()} characters.</p>
      ) : null}
    </article>
  );
}

export function OutlinePane({
  structure,
  content,
  activeId,
  onSelect,
}: {
  structure: Load<RemoteStructureResponse>;
  content: Load<RemoteContentResponse>;
  activeId: string | null;
  onSelect: (sec: RemoteSectionDto) => void;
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
        <Reader content={content} heading={active?.title ?? "Full document"} />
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

/** One extracted table: typed column chips, then a JSON TableQuery runner (never SQL). */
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
  const [raw, setRaw] = useState("");
  const [error, setError] = useState<string | null>(null);
  const columns = tableColumns(table);
  const rows = tableRowCount(table);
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
          const parsed = parseTableQuery(Number.parseInt(limit, 10), raw);
          setError(parsed.ok ? null : parsed.error);
          if (parsed.ok) onRun(parsed.query);
        }}
      >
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
        <Button type="submit" size="sm" variant="secondary" disabled={result.kind === "loading"}>
          {result.kind === "loading" ? "Running…" : "Run query"}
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
  const [tables, setTables] = useState<Load<RemoteTableDto[]>>({ kind: "idle" });
  const [results, setResults] = useState<Record<string, Load<RemoteTableQueryResult>>>({});

  const read = (sectionId: string | null) => {
    setActiveId(sectionId);
    setContent(LOADING);
    void load(() =>
      api.getKbDocumentContent(kbId, doc.id, {
        ...(sectionId ? { section: sectionId } : {}),
        maxChars: READ_MAX_CHARS,
      }),
    ).then(setContent);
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
          ]}
        />
      </div>
      {tab === "outline" ? (
        <OutlinePane
          structure={structure}
          content={content}
          activeId={activeId}
          onSelect={(sec) => read(sec.id)}
        />
      ) : (
        <TablesPane tables={tables} results={results} onRun={run} />
      )}
    </Modal>
  );
}
