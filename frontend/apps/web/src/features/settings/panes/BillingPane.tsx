import type { BillingPlanDto, CheckoutRequest } from "@rantai/api-client";
import { Badge, Button, Card, EmptyState } from "@rantai/ui";
import { useState } from "react";
import type { Edition, RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { LiveNote, Row, Section } from "../Row";
import {
  creditBreakdown,
  formatCredits,
  formatMoney,
  planSummary,
  startCheckout,
  tierLabel,
} from "../billing";

const TOPUP_CREDITS = 1000;

type PendingPurchase =
  | { kind: "topup"; credits: number; label: string; key: string }
  | { kind: "plan"; plan: BillingPlanDto; label: string; key: string };

function OnPremBilling() {
  return (
    <>
      <Section>
        <Card
          soft
          title="Billing is managed by your organization"
          description="This workspace runs on your own infrastructure. Plan licensing and provider keys are configured by your administrator."
          actions={<Badge tone="success">Self-hosted</Badge>}
        />
      </Section>
      <Section
        title="Model access"
        description="Models are billed directly through your organization's configured provider accounts."
      >
        <Row
          label="Bring your own keys"
          description="Manage LLM provider credentials and spend guardrails in the Admin console."
        >
          <Badge>Admin managed</Badge>
        </Row>
      </Section>
    </>
  );
}

function CloudBilling({ api }: { api: RantaiApi }) {
  const [me, reloadMe] = useResource(() => api.getMe(), api);
  const [subscription] = useResource(() => api.getBillingSubscription(), api);
  const [invoices] = useResource(() => api.listBillingInvoices(), api);
  const [plans, reloadPlans] = useResource(() => api.listBillingPlans(), api);
  const [credits, reloadCredits] = useResource(() => api.getBillingCredits(), api);
  const [pending, setPending] = useState<PendingPurchase | null>(null);
  const [busy, setBusy] = useState(false);
  const [checkoutNote, setCheckoutNote] = useState<{
    text: string;
    tone: "muted" | "danger";
  } | null>(null);

  const confirmPurchase = async () => {
    if (!pending || busy) return;
    setBusy(true);
    setCheckoutNote({ text: "Creating checkout order…", tone: "muted" });
    const req: CheckoutRequest =
      pending.kind === "topup"
        ? { kind: "topup", credits: pending.credits }
        : { kind: "plan", tier: pending.plan.tier };
    try {
      const order = await startCheckout(api, req, pending.key);
      setCheckoutNote({
        text: `Order ${order.externalOrderId} created (${order.status}). Complete payment with your billing administrator.`,
        tone: "muted",
      });
      setPending(null);
      reloadCredits();
    } catch (err) {
      setCheckoutNote({ text: failureOf(err).message, tone: "danger" });
    } finally {
      setBusy(false);
    }
  };

  const sub = subscription.kind === "ready" ? subscription.data : null;
  const currentTier = sub?.planTier ?? (me.kind === "ready" ? me.data.planTier : null);
  const currentPlan =
    plans.kind === "ready" && currentTier
      ? (plans.data.data.find((p) => p.tier === currentTier) ?? null)
      : null;
  const creditSummary = credits.kind === "ready" ? creditBreakdown(credits.data) : null;
  const invoiceList = invoices.kind === "ready" ? invoices.data.data : [];

  return (
    <>
      <Section title="Current plan">
        {me.kind === "loading" ? <LiveNote>Loading subscription…</LiveNote> : null}
        {me.kind === "error" ? (
          <Row label="Subscription status unavailable" description={failureCopy(me.reason)}>
            <Button size="sm" variant="ghost" onClick={reloadMe}>
              Retry
            </Button>
          </Row>
        ) : null}
        {me.kind === "ready" ? (
          <Card
            soft
            title={
              currentPlan
                ? `${tierLabel(currentPlan.tier)} · ${currentPlan.price.amount === 0 ? "Free" : `${formatMoney(currentPlan.price)} / month`}`
                : `${currentTier ?? "free"} plan`
            }
            description={
              creditSummary
                ? `${creditSummary.total} (${creditSummary.detail})`
                : "Workspace plan entitlement from your account."
            }
            actions={<Badge tone="accent">{currentTier ?? "free"}</Badge>}
          />
        ) : null}
      </Section>

      <Section title="Credits">
        {credits.kind === "loading" ? <LiveNote>Loading credit balance…</LiveNote> : null}
        {credits.kind === "error" ? (
          <Row label="Credit balance unavailable" description={failureCopy(credits.reason)}>
            <Button size="sm" variant="ghost" onClick={reloadCredits}>
              Retry
            </Button>
          </Row>
        ) : null}
        {credits.kind === "ready" ? (
          <Row
            label={`Extra credits · ${formatCredits(credits.data.topupRemaining)}`}
            description="Used after included monthly credits run out. Never expire."
          >
            <Button
              size="sm"
              variant="primary"
              disabled={busy}
              onClick={() => {
                setCheckoutNote(null);
                setPending({
                  kind: "topup",
                  credits: TOPUP_CREDITS,
                  label: `${formatCredits(TOPUP_CREDITS)} extra credits`,
                  key: globalThis.crypto.randomUUID(),
                });
              }}
            >
              Buy credits
            </Button>
          </Row>
        ) : null}

        {pending ? (
          <section className="s-confirm" aria-label="Confirm purchase">
            <div className="s-confirm__copy">
              <b>Confirm order: {pending.label}</b>
              <span>
                This creates a server-priced billing order for your workspace. You can review the
                order ID before settlement.
              </span>
            </div>
            <div className="s-confirm__acts">
              <Button size="sm" variant="ghost" disabled={busy} onClick={() => setPending(null)}>
                Cancel
              </Button>
              <Button
                size="sm"
                variant="primary"
                disabled={busy}
                onClick={() => void confirmPurchase()}
              >
                {busy ? "Creating order…" : "Confirm order"}
              </Button>
            </div>
          </section>
        ) : null}

        {checkoutNote ? <LiveNote tone={checkoutNote.tone}>{checkoutNote.text}</LiveNote> : null}
      </Section>

      <Section title="Available plans">
        {plans.kind === "loading" ? <LiveNote>Loading plans…</LiveNote> : null}
        {plans.kind === "error" ? (
          <Row label="Plans unavailable" description={failureCopy(plans.reason)}>
            <Button size="sm" variant="ghost" onClick={reloadPlans}>
              Retry
            </Button>
          </Row>
        ) : null}
        {plans.kind === "ready"
          ? plans.data.data.map((plan) => {
              const isCurrent = plan.tier === currentTier;
              return (
                <Row key={plan.tier} label={tierLabel(plan.tier)} description={planSummary(plan)}>
                  {isCurrent ? (
                    <Badge tone="success">Current</Badge>
                  ) : plan.price.amount > 0 ? (
                    <Button
                      size="sm"
                      disabled={busy}
                      onClick={() => {
                        setCheckoutNote(null);
                        setPending({
                          kind: "plan",
                          plan,
                          label: `${tierLabel(plan.tier)} (${formatMoney(plan.price)}/month)`,
                          key: globalThis.crypto.randomUUID(),
                        });
                      }}
                    >
                      Choose
                    </Button>
                  ) : (
                    <Badge>Included</Badge>
                  )}
                </Row>
              );
            })
          : null}
      </Section>

      <Section title="Invoices">
        {invoices.kind === "loading" ? <LiveNote>Loading invoices…</LiveNote> : null}
        {invoices.kind === "error" ? <LiveNote>{failureCopy(invoices.reason)}</LiveNote> : null}
        {invoices.kind === "ready" && invoiceList.length === 0 ? (
          <p className="s-sec__sub">
            No invoices yet. Completed workspace billing statements will appear here with
            downloadable receipts.
          </p>
        ) : null}
        {invoiceList.length > 0 ? (
          <table className="s-table">
            <thead>
              <tr>
                <th>Invoice</th>
                <th>Description</th>
                <th>Amount</th>
                <th>Status</th>
                <th>
                  <span className="sr-only">Receipt</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {invoiceList.map((inv) => (
                <tr key={inv.id}>
                  <td className="rai-mono">{inv.invoiceNumber}</td>
                  <td>{inv.description}</td>
                  <td>{formatMoney({ amount: inv.amountIdr, currency: "IDR" })}</td>
                  <td>
                    <Badge tone={inv.status === "paid" ? "success" : "neutral"}>{inv.status}</Badge>
                  </td>
                  <td className="s-table__end">
                    <a
                      className="rai-btn rai-btn--ghost rai-btn--sm"
                      href={api.billingInvoiceReceiptUrl(inv.id)}
                      download
                    >
                      Receipt
                    </a>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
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
