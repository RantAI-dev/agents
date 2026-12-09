import type { AdminUserRow, RoleRow } from "@rantai/api-client";
import type { BadgeTone } from "@rantai/ui";

/** "contract-reviewer" → "Contract reviewer", for slugs the roles list can't name. */
export function humanizeSlug(slug: string): string {
  const words = slug.replace(/[-_.]+/g, " ").trim();
  return words ? `${words[0]?.toUpperCase() ?? ""}${words.slice(1)}` : slug;
}

/** The role's display name when the roles list is readable, else a humanized slug. */
export function roleName(slug: string, roles: readonly Pick<RoleRow, "slug" | "name">[]): string {
  return roles.find((r) => r.slug === slug)?.name ?? humanizeSlug(slug);
}

export function statusBadge(status: string): { label: string; tone: BadgeTone } {
  switch (status) {
    case "active":
      return { label: "Active", tone: "success" };
    case "invited":
      return { label: "Invited", tone: "accent" };
    case "disabled":
      return { label: "Disabled", tone: "neutral" };
    default:
      return { label: humanizeSlug(status), tone: "neutral" };
  }
}

export function filterPeople(rows: readonly AdminUserRow[], query: string): AdminUserRow[] {
  const q = query.trim().toLowerCase();
  if (!q) return [...rows];
  return rows.filter((p) => `${p.displayName} ${p.email}`.toLowerCase().includes(q));
}
