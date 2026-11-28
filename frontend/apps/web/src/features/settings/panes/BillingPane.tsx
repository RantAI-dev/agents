import { Badge, Button, Card, EmptyState } from "@rantai/ui";
import type { Edition } from "../../../lib/api";
import { Row, Section } from "../Row";

const INVOICES = [
  { id: "i3", date: "Nov 28, 2026", total: "Rp 199.000" },
  { id: "i2", date: "Oct 28, 2026", total: "Rp 199.000" },
  { id: "i1", date: "Sep 28, 2026", total: "Rp 79.000" },
];

function OnPremBilling() {
  return (
    <>
      <Section>
        <Card
          soft
          title="Billing is managed by your organization"
          description="This workspace runs on your own servers. There's no RantAI plan or invoice to manage here."
          actions={<Badge tone="success">Self-hosted</Badge>}
        />
      </Section>
      <Section
        title="Model access"
        description="Models are reached with your organization's own keys."
      >
        <Row
          label="Bring your own keys"
          description="Provider keys are set up by an admin in the Admin console."
        >
          <Badge tone="success" dot>
            Connected
          </Badge>
        </Row>
        <Row label="Spend limits" description="Your admin sets monthly limits per team.">
          <Badge>Set by admin</Badge>
        </Row>
      </Section>
    </>
  );
}

function CloudBilling() {
  return (
    <>
      <Section>
        <Card
          soft
          title="Pro · Rp 199.000 / month"
          description="RantAI Prime included · 4,000 credits each month · Renews Dec 28, 2026"
          actions={<Button size="sm">Manage plan</Button>}
        />
      </Section>
      <Section title="Payment">
        <Row label="Visa •••• 5215" description="Expires 08/2030">
          <Button size="sm">Update card</Button>
        </Row>
        <Row
          label="Extra credits · 0"
          description="Used after your monthly credits run out. Never expire."
        >
          <Button size="sm" variant="primary">
            Buy credits
          </Button>
        </Row>
      </Section>
      <Section title="Invoices">
        <table className="s-table">
          <thead>
            <tr>
              <th>Date</th>
              <th>Total</th>
              <th>Status</th>
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {INVOICES.map((inv) => (
              <tr key={inv.id}>
                <td>{inv.date}</td>
                <td className="rai-mono">{inv.total}</td>
                <td>
                  <Badge tone="success">Paid</Badge>
                </td>
                <td className="s-table__end">
                  <Button size="sm" variant="ghost">
                    Download
                  </Button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Section>
    </>
  );
}

export function BillingPane({ edition }: { edition: Edition | null }) {
  if (edition === null) {
    return (
      <EmptyState
        icon="card"
        title="Billing details aren't available right now"
        description="We couldn't reach the server. Try again in a moment."
      />
    );
  }
  return edition === "onprem" ? <OnPremBilling /> : <CloudBilling />;
}
