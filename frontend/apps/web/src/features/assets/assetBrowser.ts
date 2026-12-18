// One scope's assets (a chat or a project), searched on the server and paged by cursor.
// Searches are debounced; an answer for an older search or scope is dropped.

import {
  ApiRequestError,
  type AssetDto,
  type AssetSelection,
  type AssetUse,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

export type AssetScope = { kind: "chat"; id: string } | { kind: "project"; id: string };

export type AssetBrowseApi = Pick<RantaiApi, "listChatAssets" | "listProjectAssets">;

export interface BrowserState {
  items: AssetDto[];
  nextCursor: string | null;
  /** First page of the current search is loading. */
  loading: boolean;
  loadingMore: boolean;
  error: string | null;
  /** `denied`: lost access; `missing`: the chat or project is gone. Retrying won't help. */
  blocked: "denied" | "missing" | null;
  /** The first page arrived at least once for the current search. */
  loaded: boolean;
}

export interface BrowserDeps {
  api: AssetBrowseApi;
  scope: AssetScope;
  /** The search already typed when the list opens. */
  query?: string;
  pageSize?: number;
  debounceMs?: number;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export const ASSET_PAGE_SIZE = 24;
export const SEARCH_DEBOUNCE_MS = 250;

/** A picked asset as the composer keeps it until the turn is sent. */
export interface AssetPick {
  id: string;
  label: string;
  thumbnailUrl: string | null;
  use: AssetUse;
}

/** The one seam from composer picks to the message request's `assetSelections`. */
export function assetSelectionsOf(picks: readonly AssetPick[]): AssetSelection[] {
  const seen = new Set<string>();
  const out: AssetSelection[] = [];
  for (const p of picks) {
    if (seen.has(p.id)) continue;
    seen.add(p.id);
    out.push({ assetId: p.id, use: p.use });
  }
  return out;
}

export function pickOf(asset: AssetDto, use: AssetUse): AssetPick {
  return { id: asset.id, label: asset.label, thumbnailUrl: asset.thumbnailUrl ?? null, use };
}

const LOAD_FAILED = "Couldn’t load images.";

export function createAssetBrowser(deps: BrowserDeps) {
  const pageSize = deps.pageSize ?? ASSET_PAGE_SIZE;
  const debounceMs = deps.debounceMs ?? SEARCH_DEBOUNCE_MS;
  const setTimer = deps.setTimer ?? ((run, ms) => setTimeout(run, ms));
  const clearTimer = deps.clearTimer ?? ((h) => clearTimeout(h as ReturnType<typeof setTimeout>));
  let state: BrowserState = {
    items: [],
    nextCursor: null,
    // Loading until the first page answers, so the list never flashes its empty state.
    loading: true,
    loadingMore: false,
    error: null,
    blocked: null,
    loaded: false,
  };
  const listeners = new Set<() => void>();
  let query = (deps.query ?? "").trim();
  let seq = 0;
  let timer: unknown = null;

  const set = (next: Partial<BrowserState>) => {
    state = { ...state, ...next };
    for (const l of listeners) l();
  };

  const fetchPage = (cursor: string | null) => {
    const q = { q: query, limit: pageSize, ...(cursor ? { cursor } : {}) };
    return deps.scope.kind === "chat"
      ? deps.api.listChatAssets(deps.scope.id, q)
      : deps.api.listProjectAssets(deps.scope.id, q);
  };

  const failure = (err: unknown): Partial<BrowserState> => {
    if (err instanceof ApiRequestError && err.status === 403)
      return { blocked: "denied", error: null };
    if (err instanceof ApiRequestError && err.status === 404)
      return { blocked: "missing", error: null };
    return { error: err instanceof ApiRequestError && err.isNetwork ? err.message : LOAD_FAILED };
  };

  const load = async () => {
    const mine = ++seq;
    set({ loading: true, loadingMore: false, error: null, blocked: null });
    try {
      const page = await fetchPage(null);
      if (mine !== seq) return;
      set({ items: page.data, nextCursor: page.nextCursor ?? null, loading: false, loaded: true });
    } catch (err) {
      if (mine !== seq) return;
      set({ loading: false, items: [], nextCursor: null, ...failure(err) });
    }
  };

  return {
    get: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    /** Loads the first page now. */
    start() {
      void load();
    },
    /** A new search term; the first page reloads after a short pause. */
    search(next: string) {
      const trimmed = next.trim();
      if (trimmed === query) return;
      query = trimmed;
      if (timer !== null) clearTimer(timer);
      set({ loading: true });
      timer = setTimer(() => {
        timer = null;
        void load();
      }, debounceMs);
    },
    retry() {
      void load();
    },
    async loadMore() {
      const cursor = state.nextCursor;
      if (!cursor || state.loading || state.loadingMore) return;
      const mine = seq;
      set({ loadingMore: true, error: null });
      try {
        const page = await fetchPage(cursor);
        if (mine !== seq) return;
        const have = new Set(state.items.map((a) => a.id));
        set({
          items: [...state.items, ...page.data.filter((a) => !have.has(a.id))],
          nextCursor: page.nextCursor ?? null,
          loadingMore: false,
        });
      } catch (err) {
        if (mine !== seq) return;
        set({ loadingMore: false, ...failure(err) });
      }
    },
    /** Drops an asset the server no longer lists here (removed or revoked). */
    drop(id: string) {
      set({ items: state.items.filter((a) => a.id !== id) });
    },
    /** Drops answers still on the way; `start` picks up again (React may stop and restart). */
    stop() {
      seq++;
      if (timer !== null) clearTimer(timer);
      timer = null;
    },
  };
}

export type AssetBrowser = ReturnType<typeof createAssetBrowser>;
