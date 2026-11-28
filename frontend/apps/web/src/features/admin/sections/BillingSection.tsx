import { Badge, Button, Card, EmptyState } from "@rantai/ui";
import type { Edition, RantaiApi } from "../../../lib/api";
import { useResource } from "../../../lib/resource";
import { creditBreakdown, formatCredits } from "../../settings/billing";
import { ErasureCard } from "./ErasureCard";
import { LiveState } from "./LiveState";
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

function Billing({ api }: { api: RantaiApi }) {
  const [credits] = useResource(() => api.getBillingCredits(), api);
  const [me] = useResource(() => api.getMe(), api);
  const plan = me.kind === "ready" ? me.data.planTier : null;
  const c = credits.kind === "ready" ? credits.data : null;
  const breakdown = c ? creditBreakdown(c) : null;
  return (
    <>
      <PageHead title="Billing" description="Your organization's plan and credits." />
      <Card
        title={plan ? `${plan.charAt(0).toUpperCase()}${plan.slice(1)} plan` : "Plan"}
        description={me.kind === "ready" ? me.data.tenantName : "Loading plan…"}
        actions={plan ? <Badge tone="accent">Current plan</Badge> : null}
      />
      <Card title="Credits" description={breakdown?.detail ?? "Credits for frontier models."}>
        {c ? (
          <div className="kpi-grid kpi-grid--3">
            <div className="kpi">
              <span className="kpi__label">Remaining</span>
              <span className="kpi__value">{formatCredits(c.totalRemaining)}</span>
              <span className="kpi__sub">All sources</span>
            </div>
            <div className="kpi">
              <span className="kpi__label">Included</span>
              <span className="kpi__value">{formatCredits(c.includedRemaining)}</span>
              <span className="kpi__sub">This period</span>
            </div>
            <div className="kpi">
              <span className="kpi__label">Top-up</span>
              <span className="kpi__value">{formatCredits(c.topupRemaining)}</span>
              <span className="kpi__sub">Carries over</span>
            </div>
          </div>
        ) : (
          <LiveState resource={credits} icon="card" what="credits" />
        )}
      </Card>
    </>
  );
}

export function BillingSection({
  edition,
  api,
  orgName,
}: {
  edition: Edition | null;
  api: RantaiApi;
  orgName: string;
}) {
  if (edition === null) {
    return (
      <EmptyState
        icon="server"
        title="Plan details aren't available right now"
        description="We couldn't reach the server. Try again in a moment."
      />
    );
  }
  return (
    <>
      {edition === "onprem" ? <ModelsAndInfra /> : <Billing api={api} />}
      <ErasureCard api={api} orgName={orgName} />
    </>
  );
}
