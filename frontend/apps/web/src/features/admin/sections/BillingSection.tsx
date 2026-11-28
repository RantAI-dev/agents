import { Badge, Button, Card, EmptyState } from "@rantai/ui";
import type { Edition } from "../../../lib/api";
import { PageHead } from "./PageHead";

const MODELS = [
  { name: "RantAI Prime", provider: "Self-hosted", status: "Running" },
  { name: "Claude Sonnet", provider: "Your Anthropic key", status: "Connected" },
  { name: "GPT", provider: "Your OpenAI key", status: "Connected" },
];

function ModelsAndInfra() {
  return (
    <>
      <PageHead
        title="Models & Infra"
        description="Models your organization runs or reaches with its own keys."
        actions={<Button size="sm">Add a model</Button>}
      />
      <Card title="Models">
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Model</th>
              <th>Runs on</th>
              <th>Status</th>
            </tr>
          </thead>
          <tbody>
            {MODELS.map((m) => (
              <tr key={m.name}>
                <td>
                  <b>{m.name}</b>
                </td>
                <td>{m.provider}</td>
                <td>
                  <Badge tone="success" dot>
                    {m.status}
                  </Badge>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>
      <Card title="Sandbox" description="Where Prisms and files are built.">
        <Badge>Isolated on your servers</Badge>
      </Card>
    </>
  );
}

function Billing() {
  return (
    <>
      <PageHead
        title="Billing"
        description="Your organization's plan, seats, and invoices."
        actions={<Button size="sm">Manage plan</Button>}
      />
      <Card
        title="Enterprise · 142 seats"
        description="Renews Dec 28, 2026 · Invoiced monthly in IDR"
        actions={<Badge tone="accent">Current plan</Badge>}
      />
      <Card title="This month" description="Credits used across the organization.">
        <div className="kpi-grid kpi-grid--3">
          <div className="kpi">
            <span className="kpi__label">Credits used</span>
            <span className="kpi__value">73%</span>
            <span className="kpi__sub">Of 600,000</span>
          </div>
          <div className="kpi">
            <span className="kpi__label">Projected</span>
            <span className="kpi__value">94%</span>
            <span className="kpi__sub">By month end</span>
          </div>
          <div className="kpi">
            <span className="kpi__label">Next invoice</span>
            <span className="kpi__value">Rp 42,5 jt</span>
            <span className="kpi__sub">Dec 28</span>
          </div>
        </div>
      </Card>
    </>
  );
}

export function BillingSection({ edition }: { edition: Edition | null }) {
  if (edition === null) {
    return (
      <EmptyState
        icon="server"
        title="Plan details aren't available right now"
        description="We couldn't reach the server. Try again in a moment."
      />
    );
  }
  return edition === "onprem" ? <ModelsAndInfra /> : <Billing />;
}
