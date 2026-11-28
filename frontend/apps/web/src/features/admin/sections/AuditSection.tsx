import { Badge, Button, Card, EmptyState, Icon, Segmented } from "@rantai/ui";
import { useState } from "react";
import { AUDIT_CATEGORIES, type AuditFilter, SAMPLE_AUDIT, auditTime, filterAudit } from "../audit";
import { PageHead } from "./PageHead";

const OUTCOME_TONE = { allowed: "success", denied: "danger", recorded: "neutral" } as const;
const OUTCOME_LABEL = { allowed: "Allowed", denied: "Denied", recorded: "Recorded" } as const;

export function AuditSection() {
  const [filter, setFilter] = useState<AuditFilter>({ query: "", category: "all" });
  const rows = filterAudit(SAMPLE_AUDIT, filter);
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
        {rows.length === 0 ? (
          <EmptyState
            icon="history"
            title="No matching events"
            description="Try another search or event type."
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
                  <td>{e.actor}</td>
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
