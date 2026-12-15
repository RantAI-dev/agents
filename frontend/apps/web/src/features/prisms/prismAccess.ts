// Real RBAC access state & helpers for Prism SharePopover (users, org-unit groups, email invites).

import type { PrismGrantDto, RantaiApi } from "@rantai/api-client";

export type GeneralAccessMode = "restricted" | "workspace" | "public";
export type GrantRole = "view" | "edit" | "admin";
export type GrantPrincipalKind = "user" | "org_unit" | "tenant" | "email_invite";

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
  const [grantsRes, me, shareDir] = await Promise.all([
    api.listPrismGrants(prismId),
    api.getMe().catch(() => null),
    api.listPrismShareDirectory(prismId).catch(() => null),
  ]);
  let directory: DirectoryPrincipal[];
  if (shareDir?.data) {
    directory = shareDir.data.map((entry) => ({
      kind: entry.kind === "org_unit" ? "org_unit" : "user",
      id: entry.id,
      label: entry.label,
      secondary: entry.secondary ?? undefined,
    }));
  } else {
    const [users, units] = await Promise.all([
      api.listAdminUsers().catch(() => null),
      api.listAdminOrgUnits().catch(() => null),
    ]);
    directory = [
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
  }
  return {
    grants: grantsRes.data,
    ownerUserId: grantsRes.ownerUserId,
    tenantId: grantsRes.tenantId,
    currentUserId: me?.userId ?? null,
    directory,
  };
}

export interface GrantBody {
  principalKind: GrantPrincipalKind;
  principalId?: string;
  email?: string;
  accessLevel: GrantRole;
}

/** An email invitee sees exactly the version on screen, never a newer draft. */
export function grantRequest(body: GrantBody, version: number) {
  return { ...body, version };
}

export function initialFrom(label: string): string {
  return (label.trim().charAt(0) || "?").toUpperCase();
}

export function isLikelyEmail(raw: string): boolean {
  const t = raw.trim();
  const at = t.indexOf("@");
  if (at <= 0 || t.includes(" ")) return false;
  const domain = t.slice(at + 1);
  return domain.includes(".") && !domain.startsWith(".") && !domain.endsWith(".");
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
  const grantedIds = new Set(grants.map((g) => g.principalId));
  const grantedEmails = new Set(
    grants.map((g) => g.email?.trim().toLowerCase()).filter((v): v is string => Boolean(v)),
  );
  const q = query.trim().toLowerCase();
  return directory
    .filter((d) => !grantedIds.has(d.id))
    .filter((d) => !d.secondary || !grantedEmails.has(d.secondary.toLowerCase()))
    .filter(
      (d) =>
        !q || d.label.toLowerCase().includes(q) || (d.secondary ?? "").toLowerCase().includes(q),
    )
    .slice(0, 6);
}
