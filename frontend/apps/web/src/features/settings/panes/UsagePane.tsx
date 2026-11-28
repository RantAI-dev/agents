import { Meter, Row, Section } from "../Row";

const BY_FEATURE = [
  { label: "Chats", percent: 48 },
  { label: "Prisms", percent: 31 },
  { label: "Agents", percent: 16 },
  { label: "Knowledge", percent: 5 },
];

export function UsagePane() {
  return (
    <>
      <Section>
        <Row label="RantAI models" description="Weekly allowance · Resets Monday 07:00">
          <span className="usage-num">62% used</span>
        </Row>
        <Meter percent={62} label="RantAI models allowance used" />
      </Section>
      <Section>
        <Row label="Other models" description="1,420 of 4,000 credits · Resets Dec 28">
          <span className="usage-num">36% used</span>
        </Row>
        <Meter percent={36} label="Credits used" />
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
