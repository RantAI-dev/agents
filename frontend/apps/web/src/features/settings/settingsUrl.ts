import { SETTINGS_TABS, type SettingsTabId } from "./tabs";

export interface SettingsDeepLink {
  tab: SettingsTabId;
  memoryOpen: boolean;
}

const VALID_TABS = new Set<string>(SETTINGS_TABS.map((t) => t.id));

/** Parses `?settings=account` or `?settings=personalization/memory` from a URL search string. */
export function parseSettingsParam(search: string): SettingsDeepLink | null {
  const raw = new URLSearchParams(search).get("settings")?.trim().toLowerCase();
  if (!raw) return null;
  if (raw === "personalization/memory" || raw === "memory") {
    return { tab: "personalization", memoryOpen: true };
  }
  if (VALID_TABS.has(raw)) {
    return { tab: raw as SettingsTabId, memoryOpen: false };
  }
  return null;
}

/** Updates `?settings=...` via `replaceState` so refreshing or sharing preserves the active pane. */
export function syncSettingsParam(open: boolean, tab: SettingsTabId, memoryOpen = false): void {
  if (typeof window === "undefined" || !window.history?.replaceState) return;
  const params = new URLSearchParams(window.location.search);
  if (open) {
    params.set(
      "settings",
      tab === "personalization" && memoryOpen ? "personalization/memory" : tab,
    );
  } else {
    params.delete("settings");
  }
  const nextSearch = params.toString();
  const nextUrl = `${window.location.pathname}${nextSearch ? `?${nextSearch}` : ""}${window.location.hash}`;
  window.history.replaceState(null, "", nextUrl);
}
