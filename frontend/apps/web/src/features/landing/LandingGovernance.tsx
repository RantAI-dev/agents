import { Badge, Button, Eyebrow, Icon, PixelAgentTile } from "@rantai/ui";
import { useState } from "react";

type DemoRole = "admin" | "editor" | "viewer";
type DeployMode = "cloud" | "selfhosted";

const ROLE_MATRIX: Record<
  DemoRole,
  {
    label: string;
    kbWrite: boolean;
    ssoConfig: boolean;
    maskedSecret: string;
    sandboxNote: string;
  }
> = {
  admin: {
    label: "Tenant Admin",
    kbWrite: true,
    ssoConfig: true,
    maskedSecret: "oidc_prod_entra_9a4f",
    sandboxNote: "Can manage OIDC SSO, group grants & audit exports",
  },
  editor: {
    label: "Project Editor",
    kbWrite: true,
    ssoConfig: false,
    maskedSecret: "oidc_••••_••••_9a4f",
    sandboxNote: "Can upload KB docs, edit shared projects & run MCP tools",
  },
  viewer: {
    label: "Workspace Viewer",
    kbWrite: false,
    ssoConfig: false,
    maskedSecret: "Restricted · Admin only",
    sandboxNote: "Read-only KB search & grounded chat within granted groups",
  },
};

const SELF_HOST_STEPS = [
  {
    title: "Start Postgres 18, Redis & object storage",
    cmd: "docker compose -f deploy/docker-compose.yml up -d",
    note: "Brings up PostgreSQL 18 with FORCE RLS, Redis, and local S3 storage.",
  },
  {
    title: "Run database migrations & start the Rust API",
    cmd: "cargo run --manifest-path backend/Cargo.toml -p agents-server",
    note: "Single compiled Rust binary—low memory footprint, OpenAPI contracts built in.",
  },
  {
    title: "Open your workspace or wire Enterprise OIDC",
    cmd: "RANTAI_EDITION=onprem bun run --cwd frontend dev",
    note: "Bring your own LLM keys or local vLLM endpoints. Zero telemetry phone-home.",
  },
] as const;

const FAQ_ITEMS = [
  {
    q: "Can we deploy RantAI Agents on our own servers or private cloud?",
    a: "Yes. Every feature runs cleanly in On-Prem edition using PostgreSQL 18, S3-compatible storage, and your own LLM providers—or launch instantly on RantAI Cloud with Google, Apple, or GitHub sign-in.",
  },
  {
    q: "How does RantAI-KB keep answers accurate and auditable?",
    a: "Documents are indexed into structured sections and extracted tables. Hybrid search returns confidence bands, inline [N] citations linked to exact page text, and query receipts showing matched and excluded rows.",
  },
  {
    q: "How is multi-tenant and team data isolated?",
    a: "Every request runs inside a PostgreSQL transaction pinned to the authenticated tenant with FORCE ROW LEVEL SECURITY, layered with 5-tier RBAC across tenants, groups, projects, knowledge bases, and memories.",
  },
  {
    q: "Does RantAI Cloud support Google, Apple, GitHub, and Enterprise SSO?",
    a: "Yes. RantAI Cloud offers one-click Google, Apple, and GitHub sign-in into isolated personal workspaces, plus DNS-verified Enterprise OIDC SSO for company domains.",
  },
] as const;

export function LandingGovernance({ onSignIn }: { onSignIn: () => void }) {
  const [role, setRole] = useState<DemoRole>("admin");
  const [deploy, setDeploy] = useState<DeployMode>("cloud");
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);
  const [openFaq, setOpenFaq] = useState<number>(0);

  const activeRole = ROLE_MATRIX[role];

  const copyCommand = (idx: number, cmd: string) => {
    if (!navigator.clipboard) return;
    void navigator.clipboard.writeText(cmd).then(() => {
      setCopiedIdx(idx);
      window.setTimeout(() => setCopiedIdx((cur) => (cur === idx ? null : cur)), 1600);
    });
  };

  return (
    <>
      <section
        id="security"
        className="lp-section lp-section--alt"
        aria-labelledby="security-heading"
      >
        <div className="lp-container">
          <div className="lp-gov-head">
            <div className="lp-section__head">
              <Eyebrow>Guarded by default</Eyebrow>
              <h2 id="security-heading" className="lp-h2">
                Five layers of access control, verified on every query.
              </h2>
              <p className="lp-lead">
                Switch roles below to see how RantAI Agents adapts permissions across Knowledge
                Bases, SSO credentials, and workspaces—enforced in Rust and PostgreSQL 18.
              </p>
            </div>

            <fieldset className="lp-role-switch" aria-label="Preview workspace as role">
              <span className="lp-role-switch__label">View as</span>
              {(["admin", "editor", "viewer"] as const).map((r) => (
                <button
                  key={r}
                  type="button"
                  aria-pressed={role === r}
                  className={role === r ? "lp-pill lp-pill--active" : "lp-pill"}
                  onClick={() => setRole(r)}
                >
                  {r[0]?.toUpperCase()}
                  {r.slice(1)}
                </button>
              ))}
            </fieldset>
          </div>

          <ul className="lp-bento">
            <li className="lp-bento__tile lp-bento__tile--wide">
              <div className="lp-bento__visual">
                <div className="lp-rls-row">
                  <span className="rai-mono">SET LOCAL app.tenant_id = $1</span>
                  <Badge tone="success" dot>
                    FORCE RLS
                  </Badge>
                </div>
                <div className="lp-rls-perm">
                  <PixelAgentTile glyph="shield" size="sm" />
                  <span>
                    <strong>{activeRole.label}</strong> — {activeRole.sandboxNote}
                  </span>
                </div>
              </div>
              <h3>Database-enforced tenant isolation</h3>
              <p>
                Every row sits behind PostgreSQL 18 FORCE RLS plus server-checked project and KB
                grants. Cross-tenant reads fail closed at the database boundary.
              </p>
            </li>

            <li className="lp-bento__tile">
              <div className="lp-bento__visual">
                <div className="lp-secret-box">
                  <Icon name={activeRole.ssoConfig ? "key" : "lock"} size={14} />
                  <span className="rai-mono">{activeRole.maskedSecret}</span>
                </div>
                <Badge tone={activeRole.ssoConfig ? "success" : "warning"}>
                  {activeRole.ssoConfig ? "Editable" : "Masked"}
                </Badge>
              </div>
              <h3>Enterprise OIDC &amp; Cloud OAuth</h3>
              <p>
                DNS-verified domain discovery for enterprises, plus Google, Apple, and GitHub on
                Cloud—with isolated personal workspaces.
              </p>
            </li>

            <li className="lp-bento__tile">
              <div className="lp-bento__visual">
                <div className="lp-acl-row">
                  <Icon name="doc" size={14} />
                  <span>Legal Policies KB</span>
                  <Badge tone={activeRole.kbWrite ? "accent" : "neutral"}>
                    {activeRole.kbWrite ? "Can upload" : "Read only"}
                  </Badge>
                </div>
                <div className="lp-acl-row">
                  <Icon name="folder" size={14} />
                  <span>Q4 Launch Project</span>
                  <Badge tone={activeRole.kbWrite ? "accent" : "neutral"}>
                    {activeRole.kbWrite ? "Can edit" : "Viewer"}
                  </Badge>
                </div>
              </div>
              <h3>Group &amp; resource grants</h3>
              <p>
                Share projects and knowledge bases with specific teammates or departments—never
                all-or-nothing.
              </p>
            </li>

            <li className="lp-bento__tile">
              <div className="lp-bento__visual">
                <div className="lp-audit-row">
                  <span className="lp-dot" />
                  <span className="rai-mono">kb.grant.created</span>
                  <Badge tone="success">Logged</Badge>
                </div>
                <div className="lp-audit-row">
                  <span className="lp-dot" />
                  <span className="rai-mono">auth.session.revoked_others</span>
                  <Badge tone="success">Logged</Badge>
                </div>
              </div>
              <h3>Immutable audit trail</h3>
              <p>
                Every sign-in, permission change, and agent tool invocation is recorded for
                compliance review.
              </p>
            </li>

            <li className="lp-bento__tile">
              <div className="lp-bento__visual">
                <div className="lp-secret-box">
                  <Icon name="server" size={14} />
                  <span className="rai-mono">CubeSandbox · KVM microVM</span>
                </div>
                <Badge tone="accent" dot>
                  Zero host access
                </Badge>
              </div>
              <h3>Sandboxed execution</h3>
              <p>
                Code execution and browser tools run inside ephemeral isolated sandboxes with no
                access to tenant secrets.
              </p>
            </li>
          </ul>
        </div>
      </section>

      <section id="deploy" className="lp-section" aria-labelledby="deploy-heading">
        <div className="lp-container lp-deploy-grid">
          <div className="lp-deploy-copy">
            <Eyebrow>Deploy your way</Eyebrow>
            <h2 id="deploy-heading" className="lp-h2">
              Start in seconds on Cloud, or run on your own metal.
            </h2>
            <p className="lp-lead">
              Same Rust engine, same RantAI-KB accuracy, same pixel-clean UI. Pick managed Cloud for
              zero ops or self-host inside your VPC.
            </p>
            <fieldset className="lp-deploy-toggle" aria-label="Deployment edition">
              <button
                type="button"
                aria-pressed={deploy === "cloud"}
                className={deploy === "cloud" ? "lp-pill lp-pill--active" : "lp-pill"}
                onClick={() => setDeploy("cloud")}
              >
                RantAI Cloud
              </button>
              <button
                type="button"
                aria-pressed={deploy === "selfhosted"}
                className={deploy === "selfhosted" ? "lp-pill lp-pill--active" : "lp-pill"}
                onClick={() => setDeploy("selfhosted")}
              >
                Self-Hosted On-Prem
              </button>
            </fieldset>
          </div>

          {deploy === "cloud" ? (
            <div className="lp-cloud-card">
              <div className="lp-cloud-card__head">
                <PixelAgentTile glyph="auto" size="lg" />
                <div>
                  <h3>Instant Cloud Workspace</h3>
                  <p>Sign in with Google, Apple, GitHub, or company SSO. Ready in 10 seconds.</p>
                </div>
              </div>
              <ul className="lp-checklist">
                <li>
                  <Icon name="check" size={14} className="lp-check-ico" />
                  <span>Dedicated isolated personal workspace on first social sign-in</span>
                </li>
                <li>
                  <Icon name="check" size={14} className="lp-check-ico" />
                  <span>Managed RantAI-KB engine with OCR, Outline v2, and table queries</span>
                </li>
                <li>
                  <Icon name="check" size={14} className="lp-check-ico" />
                  <span>Transparent Rupiah credits &amp; usage breakdown per model</span>
                </li>
              </ul>
              <div className="lp-cloud-card__cta">
                <Button variant="primary" size="lg" onClick={onSignIn}>
                  Sign in to RantAI Cloud
                </Button>
              </div>
            </div>
          ) : (
            <ol className="lp-steps">
              {SELF_HOST_STEPS.map((step, i) => (
                <li key={step.title} className="lp-step">
                  <span className="lp-step__num">{i + 1}</span>
                  <div className="lp-step__body">
                    <h3>{step.title}</h3>
                    <div className="lp-term">
                      <code className="rai-mono">
                        <span className="lp-term__prompt" aria-hidden="true">
                          $
                        </span>{" "}
                        {step.cmd}
                      </code>
                      <button
                        type="button"
                        className="lp-term__copy"
                        aria-label={`Copy step ${i + 1} command`}
                        onClick={() => copyCommand(i, step.cmd)}
                      >
                        <Icon name={copiedIdx === i ? "check" : "copy"} size={14} />
                        <span>{copiedIdx === i ? "Copied" : "Copy"}</span>
                      </button>
                    </div>
                    <p>{step.note}</p>
                  </div>
                </li>
              ))}
            </ol>
          )}
        </div>
      </section>

      <section id="faq" className="lp-section lp-section--alt" aria-labelledby="faq-heading">
        <div className="lp-container lp-faq-wrap">
          <div className="lp-section__head">
            <Eyebrow>Questions</Eyebrow>
            <h2 id="faq-heading" className="lp-h2">
              Straight answers before you deploy.
            </h2>
          </div>
          <div className="lp-faq-list">
            {FAQ_ITEMS.map((item, idx) => {
              const isOpen = openFaq === idx;
              return (
                <div key={item.q} className="lp-faq-item">
                  <button
                    type="button"
                    className="lp-faq-item__btn"
                    aria-expanded={isOpen}
                    onClick={() => setOpenFaq(isOpen ? -1 : idx)}
                  >
                    <span>{item.q}</span>
                    <Icon
                      name={isOpen ? "chevron-down" : "chevron-right"}
                      size={16}
                      className="lp-faq-item__chev"
                    />
                  </button>
                  {isOpen ? <p className="lp-faq-item__ans">{item.a}</p> : null}
                </div>
              );
            })}
          </div>
        </div>
      </section>
    </>
  );
}
