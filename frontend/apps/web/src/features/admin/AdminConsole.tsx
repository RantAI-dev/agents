import type { MeProfileDto } from "@rantai/api-client";
import { Button, EmptyState, Icon, SelectMenu, cx } from "@rantai/ui";
import { Link, useNavigate } from "@tanstack/react-router";
import { useMemo } from "react";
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
import "./adminParts.css";
import { type AdminGate, adminGate, orgInitials, seatsLabel } from "./gate";
import { type AdminAccess, accessFrom } from "./live";
import { type AdminSectionId, adminSections, groupSections, isWideSection } from "./sections";
import { AgentsSection } from "./sections/AgentsSection";
import { AiPolicySection } from "./sections/AiPolicySection";
import { AuditSection } from "./sections/AuditSection";
import { BillingSection } from "./sections/BillingSection";
import { KnowledgeSection } from "./sections/KnowledgeSection";
import { OverviewSection } from "./sections/OverviewSection";
import { PeopleSection } from "./sections/PeopleSection";
import { RolesSection } from "./sections/RolesSection";
import { SsoSection } from "./sections/SsoSection";
import { ToolsSection } from "./sections/ToolsSection";
import { WorkspaceSection } from "./sections/WorkspaceSection";

function SectionBody({
  id,
  edition,
  api,
  access,
  features,
  tenantId,
  orgName,
  onNavigatePath,
  agentId,
}: {
  id: AdminSectionId;
  edition: Edition | null;
  api: RantaiApi;
  access: AdminAccess;
  features: readonly string[];
  tenantId: string;
  orgName: string;
  onNavigatePath: (to: "/" | "/tools") => void;
  agentId?: string | undefined;
}) {
  switch (id) {
    case "overview":
      return <OverviewSection edition={edition} api={api} access={access} />;
    case "general":
      return <WorkspaceSection api={api} orgName={orgName} />;
    case "ai-policy":
      return <AiPolicySection api={api} />;
    case "people":
      return <PeopleSection api={api} access={access} />;
    case "roles":
      return <RolesSection api={api} access={access} features={features} tenantId={tenantId} />;
    case "agents":
      return (
        <AgentsSection api={api} openAgentId={agentId} onOpenChat={() => onNavigatePath("/")} />
      );
    case "knowledge":
      return <KnowledgeSection api={api} onOpenChat={() => onNavigatePath("/")} />;
    case "tools":
      return <ToolsSection api={api} onOpenTools={() => onNavigatePath("/tools")} />;
    case "sso":
      return <SsoSection api={api} />;
    case "audit":
      return <AuditSection api={api} access={access} />;
    case "billing":
      return <BillingSection edition={edition} api={api} />;
  }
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

export function AdminConsole({
  api = liveApi,
  section = "overview",
  agentId,
}: {
  api?: RantaiApi;
  /** Active section, owned by the `?section=` search param. */
  section?: AdminSectionId;
  /** `?agentId=`: the agent the Agents section opens straight into. */
  agentId?: string;
}) {
  const navigate = useNavigate();
  const health = useHealth();
  const [caps, reloadCaps] = useResource(() => api.getCapabilities(), api);
  const [me] = useResource(() => api.getMe(), api);
  const meData: MeProfileDto | null = me.kind === "ready" ? me.data : null;
  const gate = adminGate(caps, meData);
  const access = useMemo(() => accessFrom(caps), [caps]);
  const edition = editionOf(health);
  const sections = adminSections(edition);
  const [people] = useResource(
    (ok: boolean) => (ok ? api.listAdminUsers() : Promise.resolve(null)),
    gate === "ok",
  );
  const count = people.kind === "ready" && people.data ? people.data.data.length : null;
  const orgName = meData?.tenantName ?? "";
  const features = caps.kind === "ready" ? Object.keys(caps.data.features).sort() : [];
  const tenantId = caps.kind === "ready" ? String(caps.data.tenantId) : "";
  const goTo = (id: AdminSectionId) => void navigate({ to: "/admin", search: { section: id } });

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
              {[edition ? editionLabel(edition) : null, seatsLabel(count) || null]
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
                    <Link
                      to="/admin"
                      search={{ section: s.id }}
                      className="adm-nav"
                      aria-current={section === s.id ? "page" : undefined}
                    >
                      <Icon name={s.icon} size={15} />
                      {s.label}
                    </Link>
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
        <header className="adm-mbar">
          <Link to="/" className="adm-back">
            <Icon name="chevron-left" size={14} />
            Back to workspace
          </Link>
          <SelectMenu<AdminSectionId>
            ariaLabel="Admin section"
            align="end"
            value={section}
            options={sections.map((s) => ({ value: s.id, label: s.label, hint: s.group }))}
            onChange={goTo}
          />
        </header>
        {/* Keyed so each section opens at its top, like a page navigation. */}
        <div className="adm-scroll" key={section}>
          <div className={cx("adm-page", isWideSection(section) && "adm-page--wide")}>
            <SectionBody
              id={section}
              edition={edition}
              api={api}
              access={access}
              features={features}
              tenantId={tenantId}
              orgName={orgName}
              onNavigatePath={(to) => void navigate({ to })}
              agentId={agentId}
            />
          </div>
        </div>
      </main>
    </div>
  );
}
