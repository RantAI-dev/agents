import type { IconName } from "@rantai/ui";
import type { Edition } from "../../lib/api";

export const ADMIN_SECTION_IDS = [
  "overview",
  "general",
  "ai-policy",
  "billing",
  "audit",
  "people",
  "roles",
  "sso",
  "agents",
  "knowledge",
  "tools",
] as const;

export type AdminSectionId = (typeof ADMIN_SECTION_IDS)[number];

export type AdminSectionGroup = "Organization" | "Access" | "Resources";

export interface AdminSection {
  id: AdminSectionId;
  label: string;
  icon: IconName;
  group: AdminSectionGroup;
}

export function isAdminSectionId(value: unknown): value is AdminSectionId {
  return typeof value === "string" && (ADMIN_SECTION_IDS as readonly string[]).includes(value);
}

export interface AdminSearch {
  section?: AdminSectionId;
  /** With `section=agents`: open this agent's editor. */
  agentId?: string;
}

/** `?section=` for `/admin`: unknown values fall back to Overview instead of erroring. */
export function adminSearch(search: Record<string, unknown>): AdminSearch {
  if (search.section === "workspace") return { section: "general" };
  if (!isAdminSectionId(search.section)) return {};
  const agentId =
    search.section === "agents" && typeof search.agentId === "string" && search.agentId !== ""
      ? search.agentId
      : undefined;
  return agentId ? { section: search.section, agentId } : { section: search.section };
}

/** Wide sections embed tables or full workspace views; the rest are settings pages. */
export function isWideSection(id: AdminSectionId): boolean {
  return id === "agents" || id === "knowledge" || id === "tools" || id === "audit";
}

/** Sidebar order; billing reads "Billing" (Cloud) or "Models & Infra" (on-prem). */
export function adminSections(edition: Edition | null): AdminSection[] {
  return [
    { id: "overview", label: "Overview", icon: "gauge", group: "Organization" },
    { id: "general", label: "General", icon: "settings", group: "Organization" },
    { id: "ai-policy", label: "AI policy", icon: "brain", group: "Organization" },
    {
      id: "billing",
      label: edition === "onprem" ? "Models & Infra" : "Billing",
      icon: edition === "onprem" ? "server" : "card",
      group: "Organization",
    },
    { id: "audit", label: "Audit log", icon: "history", group: "Organization" },
    { id: "people", label: "People & teams", icon: "users", group: "Access" },
    { id: "roles", label: "Roles & permissions", icon: "shield", group: "Access" },
    { id: "sso", label: "Single sign-on", icon: "key", group: "Access" },
    { id: "agents", label: "Agents", icon: "bot", group: "Resources" },
    { id: "knowledge", label: "Knowledge", icon: "doc", group: "Resources" },
    { id: "tools", label: "Tools & MCP", icon: "plug", group: "Resources" },
  ];
}

export function groupSections(
  sections: readonly AdminSection[],
): Array<[AdminSectionGroup, AdminSection[]]> {
  const groups = new Map<AdminSectionGroup, AdminSection[]>();
  for (const s of sections) groups.set(s.group, [...(groups.get(s.group) ?? []), s]);
  return [...groups.entries()];
}
