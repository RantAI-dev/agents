import { Button, Card, Icon } from "@rantai/ui";
import type { Edition, RantaiApi } from "../../../lib/api";
import { useResource } from "../../../lib/resource";
import { formatCount, modelShares, usageKpis } from "../../settings/usage";
import { downloadCsv, usageCsv } from "../gate";
import { ADMIN_PERMISSIONS, type AdminAccess, canRead } from "../live";
import { LiveState } from "./LiveState";
import { PageHead } from "./PageHead";

interface OrgCounts {
  people: number | null;
  active: number | null;
  roles: number | null;
  teams: number | null;
}

/** Each count is independent: a list the admin can't read shows "—" instead of failing the page. */
async function loadCounts(api: RantaiApi, access: AdminAccess): Promise<OrgCounts> {
  const [users, roles, units] = await Promise.all([
    canRead(access, ADMIN_PERMISSIONS.usersRead) ? api.listAdminUsers().catch(() => null) : null,
    canRead(access, ADMIN_PERMISSIONS.rolesRead) ? api.listAdminRoles().catch(() => null) : null,
    canRead(access, ADMIN_PERMISSIONS.orgUnitsRead)
      ? api.listAdminOrgUnits().catch(() => null)
      : null,
  ]);
  return {
    people: users ? users.data.length : null,
    active: users ? users.data.filter((u) => u.status === "active").length : null,
    roles: roles ? roles.data.length : null,
    teams: units ? units.data.length : null,
  };
}

const show = (n: number | null) => (n === null ? "—" : formatCount(n));

export function OverviewSection({
  edition,
  api,
  access,
}: {
  edition: Edition | null;
  api: RantaiApi;
  access: AdminAccess;
}) {
  const [summary] = useResource(() => api.getUsageSummary(), api);
  // Keyed on the permission list, not the object, so a re-render never refetches.
  const permKey = access.permissions ? [...access.permissions].sort().join(",") : "";
  const [counts] = useResource(() => loadCounts(api, access), permKey);
  const usage = summary.kind === "ready" ? summary.data : null;
  const org = counts.kind === "ready" ? counts.data : null;
  const shares = usage ? modelShares(usage) : [];

  const exportCsv = () => {
    if (!usage) return;
    const day = new Date().toISOString().slice(0, 10);
    downloadCsv(`rantai-usage-${day}.csv`, usageCsv(usage));
  };

  const people = [
    {
      label: "People",
      value: show(org?.people ?? null),
      sub: `${show(org?.active ?? null)} active`,
    },
    { label: "Roles", value: show(org?.roles ?? null), sub: "Defined in this organization" },
    { label: "Teams", value: show(org?.teams ?? null), sub: "Org units" },
  ];

  return (
    <>
      <PageHead
        title="Overview"
        description={`How your organization is using RantAI${usage ? ` over the last ${usage.windowDays} days` : ""}.`}
        actions={
          <Button
            size="sm"
            icon={<Icon name="doc" size={14} />}
            disabled={!usage}
            onClick={exportCsv}
          >
            Export CSV
          </Button>
        }
      />
      <div className="kpi-grid">
        {people.map((k) => (
          <div key={k.label} className="kpi">
            <span className="kpi__label">{k.label}</span>
            <span className="kpi__value">{k.value}</span>
            <span className="kpi__sub">{k.sub}</span>
          </div>
        ))}
      </div>
      {usage ? (
        <div className="kpi-grid">
          {usageKpis(usage).map((k) => (
            <div key={k.label} className="kpi">
              <span className="kpi__label">{k.label}</span>
              <span className="kpi__value">{k.value}</span>
              <span className="kpi__sub">
                {k.label === "Estimated cost" && edition === "onprem"
                  ? "At your providers' list prices"
                  : `Last ${usage.windowDays} days`}
              </span>
            </div>
          ))}
        </div>
      ) : (
        <LiveState resource={summary} icon="gauge" what="usage" />
      )}
      <Card title="Usage by model" description="Share of tokens in this window.">
        {usage && shares.length === 0 ? <p className="adm-live">No usage yet.</p> : null}
        {shares.length > 0 ? (
          <table className="adm-tbl">
            <thead>
              <tr>
                <th>Model</th>
                <th>Requests</th>
                <th>Tokens</th>
                <th>Cost</th>
                <th>Share</th>
              </tr>
            </thead>
            <tbody>
              {shares.map((m) => (
                <tr key={m.model}>
                  <td>
                    <b>{m.label}</b>
                  </td>
                  <td className="num">{formatCount(m.requests)}</td>
                  <td className="num">{formatCount(m.tokens)}</td>
                  <td className="num">{m.cost}</td>
                  <td>
                    <span className="share">
                      <span className="share__track">
                        <span style={{ width: `${m.percent}%` }} />
                      </span>
                      <span className="num">{m.percent}%</span>
                    </span>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
      </Card>
    </>
  );
}
