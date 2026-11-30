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
  /** Extra search terms (control names & concepts) matched by the Settings rail filter. */
  keywords?: readonly string[];
}

export const SETTINGS_TABS: readonly SettingsTab[] = [
  {
    id: "account",
    label: "Account",
    icon: "user",
    keywords: ["profile", "name", "email", "device", "devices", "sessions", "sign out"],
  },
  {
    id: "billing",
    label: "Billing",
    icon: "card",
    keywords: ["plan", "plans", "credits", "topup", "invoice", "invoices", "payment", "byok"],
  },
  {
    id: "usage",
    label: "Usage",
    icon: "gauge",
    keywords: ["tokens", "cost", "requests", "models", "daily", "chart", "activity"],
  },
  {
    id: "appearance",
    label: "Appearance",
    icon: "palette",
    groupStart: true,
    keywords: ["theme", "dark", "light", "width", "chat width", "narrow", "wide"],
  },
  {
    id: "personalization",
    label: "Personalization",
    icon: "brain",
    keywords: ["memory", "memories", "instructions", "past chats", "nickname", "role", "sensitive"],
  },
  {
    id: "capabilities",
    label: "Capabilities",
    icon: "briefcase",
    keywords: ["prisms", "charts", "diagrams", "files", "tools"],
  },
  {
    id: "notifications",
    label: "Notifications",
    icon: "bell",
    keywords: ["alerts", "email", "mentions", "shared", "responses"],
  },
  {
    id: "privacy",
    label: "Privacy",
    icon: "shield",
    keywords: ["data", "training", "incognito", "retention", "security"],
  },
];

export function isSettingsTab(value: unknown): value is SettingsTabId {
  return typeof value === "string" && (SETTINGS_TAB_IDS as readonly string[]).includes(value);
}

export function settingsTabOrDefault(value: unknown): SettingsTabId {
  return isSettingsTab(value) ? value : "account";
}

/** Tabs whose label or control keywords match the rail search; empty query keeps all eight. */
export function filterTabs(
  query: string,
  tabs: readonly SettingsTab[] = SETTINGS_TABS,
): SettingsTab[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...tabs];
  return tabs.filter(
    (t) =>
      t.label.toLowerCase().includes(q) ||
      (t.keywords?.some((kw) => kw.toLowerCase().includes(q)) ?? false),
  );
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
