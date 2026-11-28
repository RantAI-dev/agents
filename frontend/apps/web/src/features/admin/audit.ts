export type AuditCategory = "access" | "tools" | "sign-in" | "settings";
export type AuditOutcome = "allowed" | "denied" | "recorded" | "error";

export interface AuditEvent {
  id: string;
  at: string;
  actor: string;
  category: AuditCategory;
  action: string;
  target: string;
  outcome: AuditOutcome;
}

export const AUDIT_CATEGORIES: ReadonlyArray<{ value: AuditCategory | "all"; label: string }> = [
  { value: "all", label: "All" },
  { value: "sign-in", label: "Sign-in" },
  { value: "access", label: "Access" },
  { value: "tools", label: "Tools" },
  { value: "settings", label: "Settings" },
];

export const SAMPLE_AUDIT: readonly AuditEvent[] = [
  {
    id: "e6",
    at: "2026-11-28T16:04:12.000Z",
    actor: "Budi Santoso",
    category: "tools",
    action: "Used a tool",
    target: "Google Drive · Legal SOP folder",
    outcome: "allowed",
  },
  {
    id: "e5",
    at: "2026-11-28T15:58:03.000Z",
    actor: "Dina Pratama",
    category: "tools",
    action: "Approved an action",
    target: "DocuSign · Acme NDA v2",
    outcome: "allowed",
  },
  {
    id: "e4",
    at: "2026-11-28T15:41:29.000Z",
    actor: "Shiro",
    category: "access",
    action: "Granted access",
    target: "DocuSign → Legal team",
    outcome: "recorded",
  },
  {
    id: "e3",
    at: "2026-11-28T14:12:40.000Z",
    actor: "Unknown",
    category: "sign-in",
    action: "Sign-in attempt",
    target: "maya@acme.co",
    outcome: "denied",
  },
  {
    id: "e2",
    at: "2026-11-28T11:20:05.000Z",
    actor: "Maya Lestari",
    category: "sign-in",
    action: "Signed in with SSO",
    target: "Microsoft Entra ID",
    outcome: "allowed",
  },
  {
    id: "e1",
    at: "2026-11-28T09:02:51.000Z",
    actor: "Shiro",
    category: "settings",
    action: "Changed a setting",
    target: "Require approval before sending email",
    outcome: "recorded",
  },
];

export interface AuditFilter {
  query: string;
  category: AuditCategory | "all";
}

export function filterAudit(events: readonly AuditEvent[], filter: AuditFilter): AuditEvent[] {
  const q = filter.query.trim().toLowerCase();
  return events.filter((e) => {
    if (filter.category !== "all" && e.category !== filter.category) return false;
    if (!q) return true;
    return [e.actor, e.action, e.target].some((field) => field.toLowerCase().includes(q));
  });
}

/** `16:04:12 UTC` from an RFC 3339 timestamp, independent of the viewer's time zone. */
export function auditTime(at: string): string {
  const d = new Date(at);
  if (Number.isNaN(d.getTime())) return at;
  return `${d.toISOString().slice(11, 19)} UTC`;
}
