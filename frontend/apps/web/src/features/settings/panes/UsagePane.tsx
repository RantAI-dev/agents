import type { RantaiApi } from "../../../lib/api";
import { failureCopy, useResource } from "../../../lib/resource";
import { LiveNote, Meter, Row, Section } from "../Row";
import { creditBreakdown } from "../billing";

const BY_FEATURE = [
  { label: "Chats", percent: 48 },
  { label: "Prisms", percent: 31 },
  { label: "Agents", percent: 16 },
  { label: "Knowledge", percent: 5 },
];

export function UsagePane({ api }: { api: RantaiApi }) {
  const [credits] = useResource(() => api.getBillingCredits(), api);
  const live = credits.kind === "ready" ? creditBreakdown(credits.data) : null;
  return (
    <>
      <Section>
        <Row label="RantAI models" description="Weekly allowance · Resets Monday 07:00">
          <span className="usage-num">62% used</span>
        </Row>
        <Meter percent={62} label="RantAI models allowance used" />
      </Section>
      <Section>
        <Row label="Other models" description={live ? live.detail : "Credits for frontier models"}>
          <span className="usage-num">{live ? live.total : "—"}</span>
        </Row>
        {credits.kind === "loading" ? <LiveNote>Loading credits…</LiveNote> : null}
        {credits.kind === "error" ? <LiveNote>{failureCopy(credits.reason)}</LiveNote> : null}
      </Section>
      <Section title="This week by feature">
        <div className="usage-list">
          {BY_FEATURE.map((f) => (
            <div key={f.label} className="usage-item">
              <div className="usage-item__head">
                <span>{f.label}</span>
                <span>{f.percent}%</span>
              </div>
              <Meter percent={f.percent} label={`${f.label} share of usage`} />
            </div>
          ))}
        </div>
      </Section>
    </>
  );
}
