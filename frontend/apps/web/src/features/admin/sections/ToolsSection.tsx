import { Badge, Button, Card, Icon, Switch } from "@rantai/ui";
import { useState } from "react";
import { PageHead } from "./PageHead";

const TOOLS = [
  { name: "Linear", access: "Read only", who: "Legal", status: "Connected" },
  { name: "DocuSign", access: "Asks before sending", who: "Legal", status: "Connected" },
  { name: "Google Drive", access: "One shared folder", who: "Everyone", status: "Connected" },
  { name: "Finance ERP", access: "Read and check", who: "Finance", status: "Needs sign-in" },
];

const RULES = [
  {
    id: "personal",
    label: "Personal tools",
    hint: "Members can connect their own tools for private use.",
    on: true,
  },
  {
    id: "approval",
    label: "Ask before acting",
    hint: "Sending, posting, or editing outside RantAI needs approval.",
    on: true,
  },
  {
    id: "share",
    label: "Shared sign-ins",
    hint: "Let builders share their tool sign-in with a team.",
    on: false,
  },
];

export function ToolsSection() {
  const [rules, setRules] = useState(() => Object.fromEntries(RULES.map((r) => [r.id, r.on])));
  return (
    <>
      <PageHead
        title="Tools & MCP"
        description="Choose which tools people can connect and how carefully they act."
        actions={
          <Button variant="primary" size="sm" icon={<Icon name="plus" size={15} />}>
            Add a tool
          </Button>
        }
      />
      <div className="rule-grid">
        {RULES.map((r) => (
          <div key={r.id} className="rule">
            <div>
              <b>{r.label}</b>
              <span>{r.hint}</span>
            </div>
            <Switch
              checked={rules[r.id] ?? false}
              label={r.label}
              onCheckedChange={(on) => setRules((prev) => ({ ...prev, [r.id]: on }))}
            />
          </div>
        ))}
      </div>
      <Card title="Connected tools">
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Tool</th>
              <th>What it can do</th>
              <th>Available to</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {TOOLS.map((t) => (
              <tr key={t.name}>
                <td>
                  <b>{t.name}</b>
                </td>
                <td>{t.access}</td>
                <td>{t.who}</td>
                <td>
                  <Badge
                    tone={t.status === "Connected" ? "neutral" : "warning"}
                    dot={t.status !== "Connected"}
                  >
                    {t.status}
                  </Badge>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>
    </>
  );
}
