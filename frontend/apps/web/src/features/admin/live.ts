import type { AuditEventRow, CapabilitiesResponse, CreateRoleRequest } from "@rantai/api-client";
import type { Resource } from "../../lib/resource";
import type { AuditCategory, AuditEvent } from "./audit";

/** Permission strings the backend checks for each admin surface. */
export const ADMIN_PERMISSIONS = {
  usersRead: "users.read",
  usersWrite: "users.write",
  rolesRead: "roles.read",
  rolesWrite: "roles.write",
  orgUnitsRead: "org_units.read",
  orgUnitsWrite: "org_units.write",
  auditRead: "audit.read",
} as const;

export type AdminPermission = (typeof ADMIN_PERMISSIONS)[keyof typeof ADMIN_PERMISSIONS];

/**
 * What the signed-in admin may do. `null` permissions means capabilities are still loading or
 * unavailable: reads are attempted (the server stays authoritative) but writes stay disabled.
 */
export interface AdminAccess {
  permissions: ReadonlySet<string> | null;
}

export function accessFrom(caps: Resource<CapabilitiesResponse>): AdminAccess {
  return { permissions: caps.kind === "ready" ? new Set(caps.data.permissions) : null };
}

export function canRead(access: AdminAccess, permission: AdminPermission): boolean {
  return (
    access.permissions === null || access.permissions.has("*") || access.permissions.has(permission)
  );
}

export function canWrite(access: AdminAccess, permission: AdminPermission): boolean {
  return Boolean(access.permissions?.has("*") || access.permissions?.has(permission));
}

function categoryOf(row: AuditEventRow): AuditCategory {
  const action = row.action.toLowerCase();
  if (action.startsWith("auth") || action.includes("login") || action.includes("sso")) {
    return "sign-in";
  }
  if (action.startsWith("mcp") || action.startsWith("tool")) return "tools";
  if (
    action.startsWith("admin.role") ||
    action.startsWith("admin.user") ||
    action.includes("grant") ||
    action.includes("access")
  ) {
    return "access";
  }
  return "settings";
}

function shortId(id: string): string {
  return id.length > 8 ? `${id.slice(0, 8)}…` : id;
}

/** Maps a wire audit row onto the console's display shape without inventing names. */
export function auditEventFromRow(row: AuditEventRow): AuditEvent {
  return {
    id: row.id,
    at: row.occurredAt,
    actor: row.actorUserId ? shortId(row.actorUserId) : "System",
    category: categoryOf(row),
    action: row.action,
    target: row.resourceId ? `${row.resourceKind} · ${shortId(row.resourceId)}` : row.resourceKind,
    outcome: row.outcome,
  };
}

export const SLUG_RE = /^[a-z][a-z0-9_-]{1,62}$/;

/** Validates the New role form; permissions are comma or space separated. */
export function roleRequestFrom(
  name: string,
  slug: string,
  permissions: string,
): { ok: true; body: CreateRoleRequest } | { ok: false; message: string } {
  const cleanName = name.trim();
  const cleanSlug = slug.trim().toLowerCase();
  if (!cleanName) return { ok: false, message: "Give the role a name." };
  if (!SLUG_RE.test(cleanSlug)) {
    return { ok: false, message: "Use a short lowercase id, like contract-reviewer." };
  }
  const perms = [...new Set(permissions.split(/[\s,]+/).filter(Boolean))];
  return { ok: true, body: { name: cleanName, slug: cleanSlug, permissions: perms } };
}
