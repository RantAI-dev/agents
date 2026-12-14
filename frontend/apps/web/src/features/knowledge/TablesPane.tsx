import type { RemoteTableDto, RemoteTableQueryResult } from "@rantai/api-client";
import { Button, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import "../../styles/kbInspector.css";
import { Pending } from "./Pending";
import {
  type Load,
  buildTableQuery,
  cellText,
  parseTableQuery,
  tableColumns,
  tableRowCount,
  tableTitle,
} from "./inspector";

/** Rows as a grid; a column of numbers lines up on its digits. */
export function ResultGrid({ result }: { result: RemoteTableQueryResult }) {
  const columns = result.columns ?? [];
  const rows = result.rows ?? [];
  if (rows.length === 0) return <p className="kb-note">No rows.</p>;
  const numeric = columns.map((_, c) =>
    rows.every((r) => r[c] === null || r[c] === undefined || typeof r[c] === "number"),
  );
  return (
    // A region that scrolls must be reachable from the keyboard.
    // biome-ignore lint/a11y/noNoninteractiveTabindex: see above.
    <section className="kbi-grid-wrap" aria-label="Rows" tabIndex={0}>
      <table className="kbi-grid">
        <thead>
          <tr>
            {columns.map((c, i) => (
              <th key={c} className={numeric[i] ? "is-number" : undefined}>
                {c}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((row, r) => (
            <tr key={`r${r.toString()}`}>
              {row.map((cell, c) => (
                <td key={`c${c.toString()}`} className={numeric[c] ? "is-number" : undefined}>
                  {cellText(cell)}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </section>
  );
}

export function QueryResultTable({ result }: { result: RemoteTableQueryResult }) {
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
      <ResultGrid result={result} />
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
    const q = buildTableQuery(columns, {
      limit,
      filter: { column: filterCol, op: filterOp, value: filterVal },
      order: { column: orderCol, dir: orderDir },
    });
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
            <SelectMenu
              ariaLabel="Filter column"
              value={filterCol}
              options={[
                { value: "", label: "All rows (no filter)" },
                ...columns.map((c) => ({ value: c.name, label: c.name })),
              ]}
              onChange={setFilterCol}
            />
            {filterCol ? (
              <>
                <SelectMenu
                  ariaLabel="Filter operator"
                  value={filterOp}
                  options={[
                    { value: "=", label: "=" },
                    { value: "!=", label: "!=" },
                    { value: "contains", label: "contains" },
                    { value: ">", label: ">" },
                    { value: "<", label: "<" },
                  ]}
                  onChange={setFilterOp}
                />
                <input
                  className="field__input"
                  aria-label="Filter value"
                  placeholder="Value…"
                  value={filterVal}
                  onChange={(e) => setFilterVal(e.target.value)}
                />
              </>
            ) : null}
            <SelectMenu
              ariaLabel="Sort column"
              value={orderCol}
              options={[
                { value: "", label: "Default order" },
                ...columns.map((c) => ({ value: c.name, label: `Sort: ${c.name}` })),
              ]}
              onChange={setOrderCol}
            />
            {orderCol ? (
              <SelectMenu
                ariaLabel="Sort direction"
                value={orderDir}
                options={[
                  { value: "asc", label: "Asc" },
                  { value: "desc", label: "Desc" },
                ]}
                onChange={(v) => setOrderDir(v as "asc" | "desc")}
              />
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
