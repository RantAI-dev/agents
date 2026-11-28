import { Badge, Button, Card, EmptyState, Icon, Segmented } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { useResource } from "../../../lib/resource";
import { AUDIT_CATEGORIES, type AuditFilter, auditTime, filterAudit } from "../audit";
import { ADMIN_PERMISSIONS, type AdminAccess, auditEventFromRow, canRead } from "../live";
import { LiveState, NoAccess } from "./LiveState";
import { PageHead } from "./PageHead";

const OUTCOME_TONE = {
  allowed: "success",
  denied: "danger",
  recorded: "neutral",
  error: "warning",
} as const;
const OUTCOME_LABEL = {
  allowed: "Allowed",
  denied: "Denied",
  recorded: "Recorded",
  error: "Error",
} as const;

export const AUDIT_PAGE_SIZE = 100;

export function AuditSection({ api, access }: { api: RantaiApi; access: AdminAccess }) {
  const [filter, setFilter] = useState<AuditFilter>({ query: "", category: "all" });
  const allowed = canRead(access, ADMIN_PERMISSIONS.auditRead);
  const [events] = useResource(
    (ok: boolean) =>
      ok ? api.listAdminAuditEvents(AUDIT_PAGE_SIZE) : Promise.resolve({ data: [] }),
    allowed,
  );
  const all = events.kind === "ready" ? events.data.data.map(auditEventFromRow) : [];
  const rows = filterAudit(all, filter);

  return (
    <>
      <PageHead
        title="Audit Log"
        description="Every sign-in, access change, and tool action. Entries can't be edited or deleted."
        actions={
          <Button size="sm" icon={<Icon name="lock" size={14} />} disabled>
            Read only
          </Button>
        }
      />
      <div className="audit-bar">
        <label className="audit-search">
          <Icon name="search" size={15} />
          <input
            placeholder="Search people, actions, or targets"
            aria-label="Search the audit log"
            value={filter.query}
            onChange={(e) => setFilter((f) => ({ ...f, query: e.target.value }))}
          />
        </label>
        <Segmented
          label="Event type"
          options={AUDIT_CATEGORIES}
          value={filter.category}
          onChange={(category) => setFilter((f) => ({ ...f, category }))}
        />
      </div>
      <Card>
        {!allowed ? (
          <NoAccess icon="history" what="the audit log" />
        ) : events.kind !== "ready" ? (
          <LiveState resource={events} icon="history" what="audit events" />
        ) : rows.length === 0 ? (
          <EmptyState
            icon="history"
            title={all.length === 0 ? "No events yet" : "No matching events"}
            description={
              all.length === 0
                ? "Sign-ins and admin changes will show up here."
                : "Try another search or event type."
            }
          />
        ) : (
          <table className="adm-tbl">
            <thead>
              <tr>
                <th>Time</th>
                <th>Who</th>
                <th>What</th>
                <th>Target</th>
                <th>Result</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((e) => (
                <tr key={e.id}>
                  <td className="num rai-muted">{auditTime(e.at)}</td>
                  <td className="rai-mono">{e.actor}</td>
                  <td>
                    <b>{e.action}</b>
                  </td>
                  <td>{e.target}</td>
                  <td>
                    <Badge tone={OUTCOME_TONE[e.outcome]}>{OUTCOME_LABEL[e.outcome]}</Badge>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>
    </>
  );
}
