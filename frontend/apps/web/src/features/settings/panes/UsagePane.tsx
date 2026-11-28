import type { RantaiApi } from "../../../lib/api";
import { failureCopy, useResource } from "../../../lib/resource";
import { LiveNote, Meter, Row, Section } from "../Row";
import { creditBreakdown } from "../billing";
import { formatCount, modelShares, usageKpis } from "../usage";

export function UsagePane({ api }: { api: RantaiApi }) {
  const [summary] = useResource(() => api.getUsageSummary(), api);
  const [credits] = useResource(() => api.getBillingCredits(), api);
  const live = credits.kind === "ready" ? creditBreakdown(credits.data) : null;
  const usage = summary.kind === "ready" ? summary.data : null;
  const shares = usage ? modelShares(usage) : [];
  return (
    <>
      <Section title={`Workspace · last ${usage?.windowDays ?? 30} days`}>
        {usage ? (
          <div className="usage-kpis">
            {usageKpis(usage).map((k) => (
              <div key={k.label} className="usage-kpi">
                <span className="usage-kpi__label">{k.label}</span>
                <b className="usage-num">{k.value}</b>
              </div>
            ))}
          </div>
        ) : null}
        {summary.kind === "loading" ? <LiveNote>Loading usage…</LiveNote> : null}
        {summary.kind === "error" ? <LiveNote>{failureCopy(summary.reason)}</LiveNote> : null}
      </Section>
      <Section>
        <Row label="Other models" description={live ? live.detail : "Credits for frontier models"}>
          <span className="usage-num">{live ? live.total : "—"}</span>
        </Row>
        {credits.kind === "loading" ? <LiveNote>Loading credits…</LiveNote> : null}
        {credits.kind === "error" ? <LiveNote>{failureCopy(credits.reason)}</LiveNote> : null}
      </Section>
      <Section title="By model">
        {usage && shares.length === 0 ? <LiveNote>No usage in this window yet.</LiveNote> : null}
        <div className="usage-list">
          {shares.map((m) => (
            <div key={m.model} className="usage-item">
              <div className="usage-item__head">
                <span>{m.label}</span>
                <span className="usage-item__meta">
                  {formatCount(m.requests)} req · {formatCount(m.tokens)} tokens · {m.cost}
                </span>
                <span>{m.percent}%</span>
              </div>
              <Meter percent={m.percent} label={`${m.label} share of tokens`} />
            </div>
          ))}
        </div>
      </Section>
    </>
  );
}
