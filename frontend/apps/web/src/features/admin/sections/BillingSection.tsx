import { Card, EmptyState } from "@rantai/ui";
import type { Edition, RantaiApi } from "../../../lib/api";
import { useResource } from "../../../lib/resource";
import { formatCredits } from "../../settings/billing";
import { LiveState } from "./LiveState";
import { PageHead } from "./PageHead";
import { type Stat, StatRow } from "./StatRow";

/** On-prem has no model registry API yet, so this says where routing lives instead of guessing. */
function ModelsAndInfra() {
  return (
    <>
      <PageHead
        title="Models & Infra"
        description="Models your organization runs or reaches with its own keys."
      />
      <Card>
        <EmptyState
          icon="server"
          title="Model routing is configured on the server"
          description="Models and provider keys come from the server environment or your model gateway. They'll be listed here once the server exposes a model registry."
        />
      </Card>
    </>
  );
}

function Billing({ api }: { api: RantaiApi }) {
  const [credits] = useResource(() => api.getBillingCredits(), api);
  const [me] = useResource(() => api.getMe(), api);
  const plan = me.kind === "ready" ? me.data.planTier : null;
  const c = credits.kind === "ready" ? credits.data : null;
  const stats: Stat[] = c
    ? [
        { label: "Remaining", value: formatCredits(c.totalRemaining), sub: "All sources" },
        { label: "Included", value: formatCredits(c.includedRemaining), sub: "This period" },
        ...(c.pooledRemaining > 0
          ? [{ label: "Team pool", value: formatCredits(c.pooledRemaining), sub: "Shared" }]
          : []),
        { label: "Top-up", value: formatCredits(c.topupRemaining), sub: "Carries over" },
      ]
    : [];
  return (
    <>
      <PageHead title="Billing" description="Your organization's plan and credits." />
      <Card
        headingLevel="h2"
        title={plan ? `${plan.charAt(0).toUpperCase()}${plan.slice(1)} plan` : "Plan"}
        description={
          me.kind === "ready" ? `${me.data.tenantName} · credits for frontier models` : undefined
        }
      >
        {c ? (
          <StatRow label="Credits" stats={stats} />
        ) : (
          <LiveState resource={credits} icon="card" what="credits" />
        )}
      </Card>
    </>
  );
}

export function BillingSection({ edition, api }: { edition: Edition | null; api: RantaiApi }) {
  if (edition === null) {
    return (
      <EmptyState
        icon="server"
        title="Plan details aren't available right now"
        description="We couldn't reach the server. Try again in a moment."
      />
    );
  }
  return edition === "onprem" ? <ModelsAndInfra /> : <Billing api={api} />;
}
