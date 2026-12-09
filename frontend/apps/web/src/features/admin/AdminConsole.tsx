import type { MeProfileDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon } from "@rantai/ui";
import { Link, useNavigate } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import {
  type Edition,
  type RantaiApi,
  editionLabel,
  editionOf,
  api as liveApi,
  useHealth,
} from "../../lib/api";
import { failureCopy, useResource } from "../../lib/resource";
import { HealthIndicator } from "../workspace/HealthIndicator";
import "./adminParity.css";
import { type AdminGate, adminGate, orgInitials, seatsLabel } from "./gate";
import { type AdminAccess, accessFrom } from "./live";
import { type AdminSection, type AdminSectionId, adminSections } from "./sections";
import { AgentsSection } from "./sections/AgentsSection";
import { AuditSection } from "./sections/AuditSection";
import { BillingSection } from "./sections/BillingSection";
import { KnowledgeSection } from "./sections/KnowledgeSection";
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
  features,
  tenantId,
  orgName,
  onNavigatePath,
}: {
  id: AdminSectionId;
  edition: Edition | null;
  api: RantaiApi;
  access: AdminAccess;
  features: readonly string[];
  tenantId: string;
  orgName: string;
  onNavigatePath: (to: "/" | "/agents" | "/knowledge" | "/tools") => void;
}) {
  switch (id) {
    case "overview":
      return <OverviewSection edition={edition} api={api} access={access} />;
    case "people":
      return <PeopleSection api={api} access={access} />;
    case "roles":
      return <RolesSection api={api} access={access} features={features} tenantId={tenantId} />;
    case "agents":
      return (
        <AgentsSection
          api={api}
          onOpenChat={() => onNavigatePath("/")}
          onOpenUserAgents={() => onNavigatePath("/agents")}
        />
      );
    case "knowledge":
      return (
        <KnowledgeSection
          api={api}
          onOpenChat={() => onNavigatePath("/")}
          onOpenUserKnowledge={() => onNavigatePath("/knowledge")}
        />
      );
    case "tools":
      return <ToolsSection api={api} onOpenTools={() => onNavigatePath("/tools")} />;
    case "sso":
      return <SsoSection api={api} />;
    case "audit":
      return <AuditSection api={api} access={access} />;
    case "billing":
      return <BillingSection edition={edition} api={api} orgName={orgName} />;
  }
}

function groupSections(sections: AdminSection[]): Array<[AdminSection["group"], AdminSection[]]> {
  const groups = new Map<AdminSection["group"], AdminSection[]>();
  for (const s of sections) groups.set(s.group, [...(groups.get(s.group) ?? []), s]);
  return [...groups.entries()];
}

/** What the console shows instead of admin sections while access is unknown or refused. */
export function AdminGateView({
  gate,
  message,
  onRetry,
}: {
  gate: Exclude<AdminGate, "ok">;
  message?: string;
  onRetry?: () => void;
}) {
  if (gate === "loading") {
    return (
      <output className="adm-gate adm-live" aria-busy="true">
        Checking your access…
      </output>
    );
  }
  if (gate === "denied") {
    return (
      <div className="adm-gate">
        <EmptyState
          icon="lock"
          title="Admins only"
          description="You need an admin role to open the admin console. Ask an organization admin for access."
          action={
            <Link to="/" className="rai-btn rai-btn--secondary rai-btn--sm">
              Back to workspace
            </Link>
          }
        />
      </div>
    );
  }
  return (
    <div className="adm-gate">
      <EmptyState
        icon="alert"
        title="Couldn't check your access"
        description={message ?? "Try again in a moment."}
        action={onRetry ? <Button onClick={onRetry}>Try again</Button> : undefined}
      />
    </div>
  );
}

export function AdminConsole({ api = liveApi }: { api?: RantaiApi }) {
  const navigate = useNavigate();
  const health = useHealth();
  const [caps, reloadCaps] = useResource(() => api.getCapabilities(), api);
  const [me] = useResource(() => api.getMe(), api);
  const meData: MeProfileDto | null = me.kind === "ready" ? me.data : null;
  const gate = adminGate(caps, meData);
  const access = useMemo(() => accessFrom(caps), [caps]);
  const edition = editionOf(health);
  const sections = adminSections(edition);
  const [active, setActive] = useState<AdminSectionId>("overview");
  const [people] = useResource(
    (ok: boolean) => (ok ? api.listAdminUsers() : Promise.resolve(null)),
    gate === "ok",
  );
  const count = people.kind === "ready" && people.data ? people.data.data.length : null;
  const orgName = meData?.tenantName ?? "";
  const features = caps.kind === "ready" ? Object.keys(caps.data.features).sort() : [];
  const tenantId = caps.kind === "ready" ? String(caps.data.tenantId) : "";

  if (gate !== "ok") {
    return (
      <div className="adm adm--gated">
        <main className="adm-main">
          <header className="adm-top">
            <Link to="/" className="adm-back">
              <Icon name="chevron-left" size={14} />
              Back to workspace
            </Link>
            <span className="adm-top__sep" aria-hidden="true" />
            <span className="adm-top__eyebrow">Admin console</span>
          </header>
          <AdminGateView
            gate={gate}
            {...(caps.kind === "error" ? { message: failureCopy(caps.reason) } : {})}
            onRetry={reloadCaps}
          />
        </main>
      </div>
    );
  }

  return (
    <div className="adm">
      <aside className="adm-side" aria-label="Admin sections">
        <Link to="/" className="adm-back">
          <Icon name="chevron-left" size={14} />
          Back to workspace
        </Link>
        <div className="adm-org">
          <span className="adm-org__ic" aria-hidden="true">
            {orgName ? orgInitials(orgName) : "—"}
          </span>
          <div className="adm-org__meta">
            <span className="adm-org__name">{orgName || "Your organization"}</span>
            <span className="adm-org__sub">
              {[edition === "onprem" ? "On-Premise" : null, seatsLabel(count)]
                .filter(Boolean)
                .join(" · ")}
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
          <div
            className={
              active === "agents" || active === "knowledge" ? "adm-page adm-page--wide" : "adm-page"
            }
          >
            <SectionBody
              id={active}
              edition={edition}
              api={api}
              access={access}
              features={features}
              tenantId={tenantId}
              orgName={orgName}
              onNavigatePath={(to) => void navigate({ to })}
            />
          </div>
        </div>
      </main>
    </div>
  );
}
