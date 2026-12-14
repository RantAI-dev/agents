import type { RemoteSectionDto, RemoteTableDto } from "@rantai/api-client";
import { failureOf } from "../../lib/resource";

/** One async pane's state; the inspector's panes are rendered straight from these. */
export type Load<T> =
  | { kind: "idle" }
  | { kind: "loading" }
  | { kind: "error"; message: string }
  | { kind: "ready"; data: T };

export const LOADING = { kind: "loading" } as const;

export async function load<T>(run: () => Promise<T>): Promise<Load<T>> {
  try {
    return { kind: "ready", data: await run() };
  } catch (err) {
    return { kind: "error", message: failureOf(err).message };
  }
}

/** Characters per section read; enough for a long pasal without paging. */
export const READ_MAX_CHARS = 12000;

/** `p.3–7`, `p.3`, or null when the section carries no pages. */
export function pageRange(sec: Pick<RemoteSectionDto, "pageStart" | "pageEnd">): string | null {
  const a = sec.pageStart ?? null;
  const b = sec.pageEnd ?? null;
  if (a === null && b === null) return null;
  if (a === null || b === null || a === b) return `p.${a ?? b}`;
  return `p.${a}–${b}`;
}

/** Outline depth for indentation; levels start at 1 on most engines, 0 on some. */
export function sectionDepth(sec: Pick<RemoteSectionDto, "level">, minLevel: number): number {
  return Math.max(0, Math.min(5, (sec.level ?? minLevel) - minLevel));
}

export function minLevelOf(sections: readonly RemoteSectionDto[]): number {
  const levels = sections.map((s) => s.level).filter((l): l is number => typeof l === "number");
  return levels.length > 0 ? Math.min(...levels) : 0;
}

export interface TableColumn {
  name: string;
  type: string | null;
}

/** Columns from the table manifest (`columns: [{ name, type }]`), else the bare header row. */
export function tableColumns(table: RemoteTableDto): TableColumn[] {
  const manifest = table.manifest as { columns?: unknown } | null | undefined;
  const cols = manifest && Array.isArray(manifest.columns) ? manifest.columns : null;
  if (cols && cols.length > 0) {
    return cols.map((c, i) => {
      if (typeof c === "string") return { name: c, type: null };
      const o = (c ?? {}) as Record<string, unknown>;
      const name = [o.name, o.column, o.key].find((v) => typeof v === "string") as
        | string
        | undefined;
      const type = [o.type, o.dtype, o.kind].find((v) => typeof v === "string") as
        | string
        | undefined;
      return { name: name ?? table.header?.[i] ?? `col_${i + 1}`, type: type ?? null };
    });
  }
  return (table.header ?? []).map((name) => ({ name, type: null }));
}

/** Row count from the manifest when the engine reports one. */
export function tableRowCount(table: RemoteTableDto): number | null {
  const m = table.manifest as Record<string, unknown> | null | undefined;
  const n = m?.row_count ?? m?.rowCount ?? m?.rows;
  return typeof n === "number" ? n : null;
}

export function tableTitle(table: RemoteTableDto, index: number): string {
  return table.title || table.caption || table.sheet || `Table ${index + 1}`;
}

function rowLimit(limit: number): number {
  return Number.isFinite(limit) && limit > 0 ? Math.min(500, Math.floor(limit)) : 25;
}

const NUMBER_TYPE = /^(number|int|integer|float|decimal)$/i;

/** The query the visual builder stands for, in the service's own grammar. */
export function buildTableQuery(
  columns: readonly TableColumn[],
  form: {
    limit: string;
    filter: { column: string; op: string; value: string };
    order: { column: string; dir: "asc" | "desc" };
  },
): Record<string, unknown> {
  const query: Record<string, unknown> = { limit: rowLimit(Number.parseInt(form.limit, 10)) };
  const { column, op } = form.filter;
  const value = form.filter.value.trim();
  if (column && value) {
    // A number column compares numbers; everything else, and `contains`, compares text.
    const type = columns.find((c) => c.name === column)?.type ?? "";
    const num = Number(value);
    const typed = NUMBER_TYPE.test(type) && op !== "contains" && !Number.isNaN(num) ? num : value;
    query.filter = [{ column, op, value: typed }];
  }
  if (form.order.column) query.order_by = [{ key: form.order.column, dir: form.order.dir }];
  return query;
}

export type ParsedQuery =
  | { ok: true; query: Record<string, unknown> }
  | { ok: false; error: string };

/**
 * The typed TableQuery to send: `{ limit }` alone, or the raw JSON override with the limit filled
 * in when it has none. Never SQL; a string or array is refused before it reaches the server.
 */
export function parseTableQuery(limit: number, raw: string): ParsedQuery {
  const rows = rowLimit(limit);
  const text = raw.trim();
  if (!text) return { ok: true, query: { limit: rows } };
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return { ok: false, error: "The query isn't valid JSON." };
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { ok: false, error: 'The query must be a JSON object, like { "limit": 25 }.' };
  }
  const query = parsed as Record<string, unknown>;
  return { ok: true, query: "limit" in query ? query : { ...query, limit: rows } };
}

export function cellText(v: unknown): string {
  if (v === null || v === undefined) return "—";
  if (typeof v === "number") return Number.isInteger(v) ? v.toString() : v.toFixed(2);
  if (typeof v === "string" || typeof v === "boolean") return String(v);
  return JSON.stringify(v);
}
