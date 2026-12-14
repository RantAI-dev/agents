import type {
  ChatCitationDto,
  KbSearchResponse,
  RemoteConfidenceDto,
  RemoteMultiVersionWarningDto,
} from "@rantai/api-client";
import type { BadgeTone } from "@rantai/ui";
import type { RantaiApi } from "../../lib/api";
import { isoDate } from "./kbUpload";

/** Optional temporal filters; only sent when the engine supports temporal search. */
export interface SearchFilters {
  /** `YYYY-MM-DD` or a full RFC 3339 timestamp. */
  asOf: string;
  includeHistory: boolean;
}

export const NO_FILTERS: SearchFilters = { asOf: "", includeHistory: false };

/** Everything a search returns beside the hits, kept so the page can explain its answer. */
export interface SearchInsights {
  confidence: RemoteConfidenceDto | null;
  degrades: string[];
  multiVersionWarning: RemoteMultiVersionWarningDto[];
  tables: NonNullable<KbSearchResponse["tables"]>;
  backend: string | null;
}

export interface KnowledgeSearchResult extends SearchInsights {
  hits: ChatCitationDto[];
}

export const EMPTY_INSIGHTS: SearchInsights = {
  confidence: null,
  degrades: [],
  multiVersionWarning: [],
  tables: [],
  backend: null,
};

const DEGRADE_COPY: Record<string, string> = {
  upstream_unavailable_fell_back_to_local_fts: "RantAI-KB was unreachable; local search answered.",
  upstream_gave_no_results: "RantAI-KB could not answer this search.",
  upstream_refused_our_key: "RantAI-KB refused this server's API key; nothing was searched.",
  reranker_unavailable: "Reranker unavailable; results are not reranked.",
  embedder_unavailable: "Embedder unavailable; keyword search only.",
};

/** A degrade is a string or `{ component, reason }`; both become one readable line. */
export function degradeText(d: unknown): string {
  if (typeof d === "string") return DEGRADE_COPY[d] ?? d.replace(/_/g, " ");
  if (d && typeof d === "object") {
    const o = d as Record<string, unknown>;
    const reason = typeof o.reason === "string" ? o.reason : "";
    if (reason && DEGRADE_COPY[reason]) return DEGRADE_COPY[reason];
    const component = typeof o.component === "string" ? o.component.replace(/_/g, " ") : "";
    const text = [component, reason.replace(/_/g, " ")].filter(Boolean).join(": ");
    return text || "Search ran in a degraded mode.";
  }
  return "Search ran in a degraded mode.";
}

export function insightsOf(res: KbSearchResponse): SearchInsights {
  return {
    confidence: res.confidence ?? null,
    degrades: (res.degrades ?? []).map(degradeText),
    multiVersionWarning: res.multiVersionWarning ?? [],
    tables: res.tables ?? [],
    backend: res.backend ?? null,
  };
}

/** Ranked passages plus confidence, degrades and version warnings; blank queries skip the call. */
export async function searchKnowledge(
  api: RantaiApi,
  query: string,
  kbIds?: readonly string[],
  filters: SearchFilters = NO_FILTERS,
): Promise<KnowledgeSearchResult> {
  const q = query.trim();
  if (!q) return { hits: [], ...EMPTY_INSIGHTS };
  const asOf = isoDate(filters.asOf);
  const res = await api.searchKb({
    query: q,
    ...(kbIds && kbIds.length > 0 ? { kbIds: [...kbIds] } : {}),
    ...(asOf ? { asOf } : {}),
    ...(filters.includeHistory ? { includeHistory: true } : {}),
  });
  return { hits: [...res.hits].sort((a, b) => b.score - a.score), ...insightsOf(res) };
}

/** `High confidence` etc.; colour only for the bands that should make a reader pause. */
export function confidenceBand(
  c: RemoteConfidenceDto | null | undefined,
): { label: string; tone: BadgeTone } | null {
  const band = c?.band?.trim().toLowerCase();
  // An uncalibrated engine reports `unknown`; a pill saying so adds nothing.
  if (!band || band === "unknown") return null;
  if (band === "high") return { label: "High confidence", tone: "success" };
  if (band === "medium" || band === "med") return { label: "Medium confidence", tone: "neutral" };
  if (band === "low") return { label: "Low confidence", tone: "warning" };
  if (band === "none" || band === "no_answer")
    return { label: "No confident match", tone: "danger" };
  return { label: `${band[0]?.toUpperCase()}${band.slice(1)} confidence`, tone: "neutral" };
}

/** `finance-policy: v1, v2` for one doc key matched in several versions. */
export function versionWarningText(w: RemoteMultiVersionWarningDto): string {
  const versions = (w.versions ?? []).filter(Boolean);
  return versions.length > 0 ? `${w.docKey}: ${versions.join(", ")}` : w.docKey;
}
