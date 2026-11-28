import { Badge, Button, Card, EmptyState } from "@rantai/ui";
import { useState } from "react";
import type { Edition, RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { LiveNote, Row, Section } from "../Row";
import { formatCredits, planSummary, startCheckout, tierLabel } from "../billing";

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

const TOPUP_CREDITS = 1000;

function CloudBilling({ api }: { api: RantaiApi }) {
  const [plans] = useResource(() => api.listBillingPlans(), api);
  const [credits] = useResource(() => api.getBillingCredits(), api);
  const [checkout, setCheckout] = useState<string | null>(null);

  const buy = async (request: Parameters<typeof startCheckout>[1]) => {
    setCheckout("Starting checkout…");
    try {
      const order = await startCheckout(api, request);
      setCheckout(`Order ${order.externalOrderId} created · ${order.status}`);
    } catch (err) {
      setCheckout(failureOf(err).message);
    }
  };

  const extra = credits.kind === "ready" ? formatCredits(credits.data.topupRemaining) : "—";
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
          label={`Extra credits · ${extra}`}
          description="Used after your monthly credits run out. Never expire."
        >
          <Button
            size="sm"
            variant="primary"
            onClick={() => void buy({ kind: "topup", credits: TOPUP_CREDITS })}
          >
            Buy credits
          </Button>
        </Row>
        {checkout ? <LiveNote>{checkout}</LiveNote> : null}
      </Section>
      <Section title="Plans">
        {plans.kind === "loading" ? <LiveNote>Loading plans…</LiveNote> : null}
        {plans.kind === "error" ? <LiveNote>{failureCopy(plans.reason)}</LiveNote> : null}
        {plans.kind === "ready"
          ? plans.data.data.map((plan) => (
              <Row key={plan.tier} label={tierLabel(plan.tier)} description={planSummary(plan)}>
                {plan.price.amount > 0 ? (
                  <Button size="sm" onClick={() => void buy({ kind: "plan", tier: plan.tier })}>
                    Choose
                  </Button>
                ) : (
                  <Badge>Included</Badge>
                )}
              </Row>
            ))
          : null}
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

export function BillingPane({ edition, api }: { edition: Edition | null; api: RantaiApi }) {
  if (edition === null) {
    return (
      <EmptyState
        icon="card"
        title="Billing details aren't available right now"
        description="We couldn't reach the server. Try again in a moment."
      />
    );
  }
  return edition === "onprem" ? <OnPremBilling /> : <CloudBilling api={api} />;
}
