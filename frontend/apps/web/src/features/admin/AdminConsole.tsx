import { Badge, Icon } from "@rantai/ui";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import {
  type Edition,
  type RantaiApi,
  editionLabel,
  editionOf,
  api as liveApi,
  useHealth,
} from "../../lib/api";
import { useResource } from "../../lib/resource";
import { HealthIndicator } from "../workspace/HealthIndicator";
import { type AdminAccess, accessFrom } from "./live";
import { type AdminSection, type AdminSectionId, adminSections } from "./sections";
import { AuditSection } from "./sections/AuditSection";
import { BillingSection } from "./sections/BillingSection";
import { OverviewSection } from "./sections/OverviewSection";
import { PeopleSection } from "./sections/PeopleSection";
import { RolesSection } from "./sections/RolesSection";
import { SsoSection } from "./sections/SsoSection";
import { ToolsSection } from "./sections/ToolsSection";

function SectionBody({
  id,
  edition,
  api,
  access,
}: { id: AdminSectionId; edition: Edition | null; api: RantaiApi; access: AdminAccess }) {
  switch (id) {
    case "overview":
      return <OverviewSection edition={edition} />;
    case "people":
      return <PeopleSection api={api} access={access} />;
    case "roles":
      return <RolesSection api={api} access={access} />;
    case "tools":
      return <ToolsSection />;
    case "sso":
      return <SsoSection />;
    case "audit":
      return <AuditSection api={api} access={access} />;
    case "billing":
      return <BillingSection edition={edition} />;
  }
}

function groupSections(sections: AdminSection[]): Array<[AdminSection["group"], AdminSection[]]> {
  const groups = new Map<AdminSection["group"], AdminSection[]>();
  for (const s of sections) groups.set(s.group, [...(groups.get(s.group) ?? []), s]);
  return [...groups.entries()];
}

export function AdminConsole({ api = liveApi }: { api?: RantaiApi }) {
  const health = useHealth();
  const [caps] = useResource(() => api.getCapabilities(), api);
  const access = accessFrom(caps);
  const edition = editionOf(health);
  const sections = adminSections(edition);
  const [active, setActive] = useState<AdminSectionId>("overview");

  return (
    <div className="adm">
      <aside className="adm-side" aria-label="Admin sections">
        <Link to="/" className="adm-back">
          <Icon name="chevron-left" size={14} />
          Back to workspace
        </Link>
        <div className="adm-org">
          <span className="adm-org__ic" aria-hidden="true">
            AC
          </span>
          <div className="adm-org__meta">
            <span className="adm-org__name">Acme Corp</span>
            <span className="adm-org__sub">
              {edition === "onprem" ? "On-Premise" : "142 seats"}
            </span>
          </div>
        </div>
        <nav aria-label="Admin">
          {groupSections(sections).map(([group, items]) => (
            <div key={group} className="adm-group">
              <h2 className="adm-group__head">{group}</h2>
              <ul>
                {items.map((s) => (
                  <li key={s.id}>
                    <button
                      type="button"
                      className="adm-nav"
                      aria-current={active === s.id ? "page" : undefined}
                      onClick={() => setActive(s.id)}
                    >
                      <Icon name={s.icon} size={15} />
                      {s.label}
                    </button>
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </nav>
        <div className="adm-side__foot">
          <HealthIndicator state={health} />
        </div>
      </aside>
      <main className="adm-main">
        <header className="adm-top">
          <span className="adm-top__eyebrow">Admin console</span>
          <Badge tone={edition === "onprem" ? "success" : "accent"}>{editionLabel(edition)}</Badge>
        </header>
        <div className="adm-scroll">
          <div className="adm-page">
            <SectionBody id={active} edition={edition} api={api} access={access} />
          </div>
        </div>
      </main>
    </div>
  );
}
