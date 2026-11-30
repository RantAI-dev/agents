// Real RBAC access state & helpers for Prism SharePopover (users, org-unit groups, workspace-wide).

import type { PrismGrantDto, RantaiApi } from "@rantai/api-client";

export type GeneralAccessMode = "restricted" | "workspace" | "public";
export type GrantRole = "view" | "edit" | "admin";

export interface DirectoryPrincipal {
  kind: "user" | "org_unit";
  id: string;
  label: string;
  secondary?: string | undefined;
}

export interface PrismAccessState {
  grants: PrismGrantDto[];
  ownerUserId: string | null;
  tenantId: string | null;
  currentUserId: string | null;
  directory: DirectoryPrincipal[];
}

export const EMPTY_ACCESS: PrismAccessState = {
  grants: [],
  ownerUserId: null,
  tenantId: null,
  currentUserId: null,
  directory: [],
};

export async function loadPrismAccess(api: RantaiApi, prismId: string): Promise<PrismAccessState> {
  const [grantsRes, me, users, units] = await Promise.all([
    api.listPrismGrants(prismId),
    api.getMe().catch(() => null),
    api.listAdminUsers().catch(() => null),
    api.listAdminOrgUnits().catch(() => null),
  ]);
  const directory: DirectoryPrincipal[] = [
    ...(users?.data ?? []).map((u) => ({
      kind: "user" as const,
      id: u.userId,
      label: u.displayName || u.email,
      secondary: u.email,
    })),
    ...(units?.data ?? []).map((o) => ({
      kind: "org_unit" as const,
      id: o.id,
      label: o.name,
      secondary: "Group",
    })),
  ];
  return {
    grants: grantsRes.data,
    ownerUserId: grantsRes.ownerUserId,
    tenantId: grantsRes.tenantId,
    currentUserId: me?.userId ?? null,
    directory,
  };
}

export function initialFrom(label: string): string {
  return (label.trim().charAt(0) || "?").toUpperCase();
}

export function roleLabel(level: string): string {
  switch (level) {
    case "admin":
      return "Admin";
    case "edit":
      return "Can edit";
    default:
      return "Can view";
  }
}

export function filterDirectory(
  directory: readonly DirectoryPrincipal[],
  grants: readonly PrismGrantDto[],
  query: string,
): DirectoryPrincipal[] {
  const granted = new Set(grants.map((g) => g.principalId));
  const q = query.trim().toLowerCase();
  return directory
    .filter((d) => !granted.has(d.id))
    .filter(
      (d) =>
        !q || d.label.toLowerCase().includes(q) || (d.secondary ?? "").toLowerCase().includes(q),
    )
    .slice(0, 6);
}
