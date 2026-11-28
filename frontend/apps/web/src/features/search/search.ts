import type { AgentDto, PrismDto, ProjectDto } from "@rantai/api-client";
import type { RecentChat } from "../workspace/data";

export type ResultKind = "chat" | "agent" | "project" | "prism";

export interface SearchResult {
  kind: ResultKind;
  id: string;
  title: string;
  detail: string;
  /** Lower is better: exact/prefix title hits outrank substring and detail hits. */
  rank: number;
}

export interface SearchSources {
  recents: readonly RecentChat[];
  projects: readonly ProjectDto[];
  agents: readonly AgentDto[];
  prisms: readonly PrismDto[];
}

export const GROUP_ORDER: readonly { kind: ResultKind; label: string }[] = [
  { kind: "chat", label: "Chats" },
  { kind: "agent", label: "Agents" },
  { kind: "project", label: "Projects" },
  { kind: "prism", label: "Prisms" },
];

function normalize(text: string): string {
  return text.toLocaleLowerCase().normalize("NFKD").replace(/\p{M}/gu, "");
}

/** Every query word must appear in title or detail; null means no match. */
export function scoreMatch(query: string, title: string, detail = ""): number | null {
  const words = normalize(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return null;
  const t = normalize(title);
  const d = normalize(detail);
  let rank = 0;
  for (const w of words) {
    if (t.startsWith(w)) rank += 0;
    else if (t.includes(w)) rank += 1;
    else if (d.includes(w)) rank += 3;
    else return null;
  }
  return rank;
}

function collect<T>(
  query: string,
  items: readonly T[],
  map: (item: T) => Omit<SearchResult, "rank">,
): SearchResult[] {
  const out: SearchResult[] = [];
  for (const item of items) {
    const base = map(item);
    const rank = scoreMatch(query, base.title, base.detail);
    if (rank !== null) out.push({ ...base, rank });
  }
  return out.sort((a, b) => a.rank - b.rank || a.title.localeCompare(b.title));
}

/** Instant, client-side filter across every named object the user can open. */
export function filterAll(query: string, sources: SearchSources): SearchResult[] {
  if (!query.trim()) return [];
  return [
    ...collect(query, sources.recents, (c) => ({
      kind: "chat",
      id: c.id,
      title: c.title,
      detail: "",
    })),
    ...collect(query, sources.agents, (a) => ({
      kind: "agent",
      id: a.id,
      title: a.name,
      detail: a.description,
    })),
    ...collect(query, sources.projects, (p) => ({
      kind: "project",
      id: p.id,
      title: p.name,
      detail: p.description,
    })),
    ...collect(query, sources.prisms, (p) => ({
      kind: "prism",
      id: p.id,
      title: p.title,
      detail: p.kind,
    })),
  ];
}

export function groupResults(
  results: readonly SearchResult[],
): { kind: ResultKind; label: string; items: SearchResult[] }[] {
  return GROUP_ORDER.map((g) => ({ ...g, items: results.filter((r) => r.kind === g.kind) })).filter(
    (g) => g.items.length > 0,
  );
}

/** Live KB retrieval waits for a pause in typing and a query long enough to be meaningful. */
export const KB_DEBOUNCE_MS = 300;
export const KB_MIN_CHARS = 3;

export function shouldSearchKb(query: string): boolean {
  return query.trim().length >= KB_MIN_CHARS;
}
