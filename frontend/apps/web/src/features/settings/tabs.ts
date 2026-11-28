import type { IconName } from "@rantai/ui";

export const SETTINGS_TAB_IDS = [
  "account",
  "billing",
  "usage",
  "appearance",
  "personalization",
  "capabilities",
  "notifications",
  "privacy",
] as const;

export type SettingsTabId = (typeof SETTINGS_TAB_IDS)[number];

export interface SettingsTab {
  id: SettingsTabId;
  label: string;
  icon: IconName;
  /** Draws a divider above this tab in the rail. */
  groupStart?: boolean;
}

export const SETTINGS_TABS: readonly SettingsTab[] = [
  { id: "account", label: "Account", icon: "user" },
  { id: "billing", label: "Billing", icon: "card" },
  { id: "usage", label: "Usage", icon: "gauge" },
  { id: "appearance", label: "Appearance", icon: "palette", groupStart: true },
  { id: "personalization", label: "Personalization", icon: "brain" },
  { id: "capabilities", label: "Capabilities", icon: "briefcase" },
  { id: "notifications", label: "Notifications", icon: "bell" },
  { id: "privacy", label: "Privacy", icon: "shield" },
];

/** API keys live on their own page (opens in a new tab), not inside the modal. */
export const API_KEYS_URL = "/api-keys";

export function isSettingsTab(value: unknown): value is SettingsTabId {
  return typeof value === "string" && (SETTINGS_TAB_IDS as readonly string[]).includes(value);
}

export function settingsTabOrDefault(value: unknown): SettingsTabId {
  return isSettingsTab(value) ? value : "account";
}

/** Tabs whose label matches the rail search; an empty query keeps all eight. */
export function filterTabs(
  query: string,
  tabs: readonly SettingsTab[] = SETTINGS_TABS,
): SettingsTab[] {
  const q = query.trim().toLowerCase();
  return q ? tabs.filter((t) => t.label.toLowerCase().includes(q)) : [...tabs];
}

/** Roving-focus movement for the vertical tab rail (wraps at both ends). */
export function tabAfterKey(
  current: SettingsTabId,
  key: string,
  tabs: readonly SettingsTab[] = SETTINGS_TABS,
): SettingsTabId | null {
  const ids = tabs.map((t) => t.id);
  const index = ids.indexOf(current);
  if (ids.length === 0) return null;
  const at = (i: number) => ids[((i % ids.length) + ids.length) % ids.length] ?? null;
  switch (key) {
    case "ArrowDown":
      return at(index + 1);
    case "ArrowUp":
      return at(index < 0 ? 0 : index - 1);
    case "Home":
      return at(0);
    case "End":
      return at(ids.length - 1);
    default:
      return null;
  }
}
