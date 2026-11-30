import type { Edition, RantaiApi } from "../../../lib/api";
import { failureCopy, useResource } from "../../../lib/resource";
import { LiveNote, Meter, Row, Section } from "../Row";
import { creditBreakdown } from "../billing";
import { dailyUsageBars, formatCount, modelShares, usageKpis } from "../usage";

export function UsagePane({
  api,
  edition = "cloud",
}: {
  api: RantaiApi;
  edition?: Edition | null;
}) {
  const [summary] = useResource(() => api.getUsageSummary(), api);
  const showCredits = edition !== "onprem";
  const [credits] = useResource(
    () => (showCredits ? api.getBillingCredits() : Promise.resolve(null)),
    `${edition ?? "unknown"}`,
  );
  const live =
    showCredits && credits.kind === "ready" && credits.data ? creditBreakdown(credits.data) : null;
  const usage = summary.kind === "ready" ? summary.data : null;
  const shares = usage ? modelShares(usage) : [];
  const days = usage ? dailyUsageBars(usage) : [];
  const activeDays = days.filter((d) => d.tokens > 0).length;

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

      {days.length > 0 ? (
        <Section
          title="Daily token activity"
          description={`${activeDays} active ${activeDays === 1 ? "day" : "days"} in this window`}
        >
          <div className="usage-chart" role="img" aria-label="Daily token usage chart">
            {days.map((d) => (
              <div
                key={d.day}
                className="usage-bar"
                title={`${d.label}: ${formatCount(d.tokens)} tokens · ${formatCount(d.requests)} req · ${d.cost}`}
              >
                <span className="usage-bar__fill" style={{ height: `${d.heightPct}%` }} />
              </div>
            ))}
          </div>
          <div className="usage-chart__axis">
            <span>{days[0]?.label}</span>
            <span>{days[days.length - 1]?.label}</span>
          </div>
        </Section>
      ) : null}

      {showCredits ? (
        <Section>
          <Row
            label="Workspace credits"
            description={live ? live.detail : "Credits for hosted frontier models"}
          >
            <span className="usage-num">{live ? live.total : "—"}</span>
          </Row>
          {credits.kind === "loading" ? <LiveNote>Loading credits…</LiveNote> : null}
          {credits.kind === "error" ? <LiveNote>{failureCopy(credits.reason)}</LiveNote> : null}
        </Section>
      ) : null}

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
