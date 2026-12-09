import { ADMIN_PERMISSIONS } from "./live";

/** Every permission the console knows of: from roles, the admin's own grants, and admin APIs. */
export function permissionUniverse(
  roles: ReadonlyArray<{ permissions: readonly string[] }>,
  own: Iterable<string> | null,
): string[] {
  const all = new Set<string>(Object.values(ADMIN_PERMISSIONS));
  for (const r of roles) for (const p of r.permissions) all.add(p);
  for (const p of own ?? []) all.add(p);
  return [...all].filter(Boolean).sort();
}

/** `agents.create` groups under "agents"; a bare key groups under itself. */
export function groupPermissions(perms: readonly string[]): Array<[string, string[]]> {
  const groups = new Map<string, string[]>();
  for (const p of [...perms].sort()) {
    const prefix = p.includes(".") ? (p.split(".")[0] ?? p) : p;
    groups.set(prefix, [...(groups.get(prefix) ?? []), p]);
  }
  return [...groups.entries()];
}

/** "Contract Reviewer" → "contract-reviewer", the id the role form suggests. */
export function slugFromName(name: string): string {
  const slug = name
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 63);
  return /^[a-z]/.test(slug) ? slug : slug ? `role-${slug}`.slice(0, 63) : "";
}

export const LEVEL_LABEL: Record<string, string> = { view: "View", edit: "Edit", admin: "Admin" };

export const RESOURCE_LABEL: Record<string, string> = {
  tenant: "Organization",
  agent: "Agent",
  prism: "Prism",
  kb: "Knowledge base",
  mcp_server: "MCP server",
  pipeline: "Pipeline",
};
