import { Card } from "@rantai/ui";
import type { Edition } from "../../../lib/api";
import { PageHead } from "./PageHead";

const BY_TEAM = [
  { team: "Legal & Compliance", people: 28, share: 40 },
  { team: "Product & Engineering", people: 54, share: 34 },
  { team: "Finance & Ops", people: 31, share: 18 },
  { team: "People & HR", people: 29, share: 8 },
];

export function OverviewSection({ edition }: { edition: Edition | null }) {
  const kpis = [
    { label: "Active people", value: "142", sub: "This month" },
    { label: "Chats", value: "18,420", sub: "+12% from last month" },
    { label: "Agents in use", value: "37", sub: "9 shared org-wide" },
    edition === "onprem"
      ? { label: "Model spend", value: "$1,428", sub: "Your own provider keys" }
      : { label: "Credits used", value: "73%", sub: "Of this month's plan" },
  ];
  return (
    <>
      <PageHead title="Overview" description="How your organization is using RantAI this month." />
      <div className="kpi-grid">
        {kpis.map((k) => (
          <div key={k.label} className="kpi">
            <span className="kpi__label">{k.label}</span>
            <span className="kpi__value">{k.value}</span>
            <span className="kpi__sub">{k.sub}</span>
          </div>
        ))}
      </div>
      <Card title="Usage by team" description="Share of this month's activity.">
        <table className="adm-tbl">
          <thead>
            <tr>
              <th>Team</th>
              <th>People</th>
              <th>Share</th>
            </tr>
          </thead>
          <tbody>
            {BY_TEAM.map((t) => (
              <tr key={t.team}>
                <td>
                  <b>{t.team}</b>
                </td>
                <td className="num">{t.people}</td>
                <td>
                  <span className="share">
                    <span className="share__track">
                      <span style={{ width: `${t.share}%` }} />
                    </span>
                    <span className="num">{t.share}%</span>
                  </span>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </Card>
    </>
  );
}
