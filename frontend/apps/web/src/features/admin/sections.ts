import type { IconName } from "@rantai/ui";
import type { Edition } from "../../lib/api";

export type AdminSectionId =
  | "overview"
  | "people"
  | "roles"
  | "tools"
  | "sso"
  | "audit"
  | "billing";

export interface AdminSection {
  id: AdminSectionId;
  label: string;
  icon: IconName;
  group: "Organization" | "Access" | "Capabilities";
}

/** Seven governance sections; the last one reads "Billing" on Cloud and "Models & Infra" on-prem. */
export function adminSections(edition: Edition | null): AdminSection[] {
  return [
    { id: "overview", label: "Overview", icon: "gauge", group: "Organization" },
    { id: "audit", label: "Audit Log", icon: "history", group: "Organization" },
    { id: "people", label: "People & Teams", icon: "users", group: "Access" },
    { id: "roles", label: "Roles & Feature Access", icon: "shield", group: "Access" },
    { id: "sso", label: "SSO & Security", icon: "key", group: "Access" },
    { id: "tools", label: "Tools & MCP", icon: "plug", group: "Capabilities" },
    {
      id: "billing",
      label: edition === "onprem" ? "Models & Infra" : "Billing",
      icon: edition === "onprem" ? "server" : "card",
      group: "Capabilities",
    },
  ];
}
