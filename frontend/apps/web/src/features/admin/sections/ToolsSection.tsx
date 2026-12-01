import type { McpCatalogItemDto, McpPolicyDto, McpServerDto } from "@rantai/api-client";
import { Button, Card, Icon, PixelIcon, Switch, cx } from "@rantai/ui";
import { useEffect, useMemo, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { ApprovalsPanel } from "../../tools/ApprovalsPanel";
import { toPixelGlyph } from "../../tools/McpCatalogGrid";
import type { ServerDetailTab } from "../../tools/McpServerDetail";
import { PipelinesPanel } from "../../tools/PipelinesPanel";
import { navigateExternalUrl } from "../../tools/tools";
import { AdminMcpServersCard } from "./AdminMcpServersCard";
import { PageHead } from "./PageHead";
import { WorkspaceFeaturesCard } from "./WorkspaceFeaturesCard";

type AdminToolsTab = "governance" | "approvals" | "pipelines";

const ADMIN_TOOLS_TABS: readonly { id: AdminToolsTab; label: string }[] = [
  { id: "governance", label: "Governance & MCP" },
  { id: "approvals", label: "Approvals" },
  { id: "pipelines", label: "Pipelines" },
];

const RULE_DEFS = [
  {
    key: "allowPersonalServers" as const,
    label: "Personal tools",
    hint: "Members can connect their own personal MCP servers for private use.",
  },
  {
    key: "requireApprovalForWrites" as const,
    label: "Ask before acting",
    hint: "Any tool not explicitly marked read-only requires human approval before executing.",
  },
  {
    key: "allowSharedDelegation" as const,
    label: "Shared sign-ins",
    hint: "Let builders delegate a shared individual MCP sign-in to approved teammates.",
  },
];

function validateOriginLine(line: string): boolean {
  try {
    const parsed = new URL(line);
    return (
      parsed.protocol === "https:" &&
      (parsed.pathname === "/" || parsed.pathname === "") &&
      !parsed.search &&
      !parsed.hash
    );
  } catch {
    return false;
  }
}

export function ToolsSection({
  api,
  initialPolicy,
  initialServers,
  initialCatalog,
  onOpenTools,
}: {
  api: RantaiApi;
  initialPolicy?: McpPolicyDto;
  initialServers?: McpServerDto[];
  initialCatalog?: McpCatalogItemDto[];
  onOpenTools?: () => void;
}) {
  const [policyRes, reloadPolicy] = useResource(
    (skip: boolean) => (skip ? Promise.resolve(initialPolicy ?? null) : api.getAdminMcpPolicy()),
    Boolean(initialPolicy),
  );
  const [serversRes, reloadServers] = useResource(
    (skip: boolean) =>
      skip
        ? Promise.resolve({ data: initialServers ?? [], nextCursor: null })
        : api.listMcpServers(),
    Boolean(initialServers),
  );
  const [catalogRes, reloadCatalog] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve({ data: initialCatalog ?? [] }) : api.listMcpCatalog(),
    Boolean(initialCatalog),
  );

  const [tab, setTab] = useState<AdminToolsTab>("governance");
  const [policy, setPolicy] = useState<McpPolicyDto | null>(initialPolicy ?? null);
  const [originsDraft, setOriginsDraft] = useState(() =>
    (initialPolicy?.allowedOrigins ?? []).join("\n"),
  );
  const [originsDirty, setOriginsDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [connectingCatalogId, setConnectingCatalogId] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [managed, setManaged] = useState<{
    id: string;
    tab: ServerDetailTab;
    hint?: string | null;
  } | null>(null);
  const [serversState, setServersState] = useState<McpServerDto[] | null>(initialServers ?? null);

  useEffect(() => {
    if (serversRes.kind === "ready") setServersState(serversRes.data.data);
  }, [serversRes]);

  useEffect(() => {
    if (policyRes.kind === "ready" && policyRes.data) {
      setPolicy(policyRes.data);
      if (!originsDirty) setOriginsDraft(policyRes.data.allowedOrigins.join("\n"));
    }
  }, [originsDirty, policyRes]);

  const servers = serversState ?? (serversRes.kind === "ready" ? serversRes.data.data : []);
  const catalog = catalogRes.kind === "ready" ? catalogRes.data.data : (initialCatalog ?? []);
  const disabledSet = useMemo(
    () => new Set(policy?.disabledCatalogIds ?? []),
    [policy?.disabledCatalogIds],
  );
  const invalidOrigins = useMemo(
    () =>
      originsDraft
        .split(/\r?\n/)
        .map((line) => line.trim())
        .filter(Boolean)
        .filter((line) => !validateOriginLine(line)),
    [originsDraft],
  );

  const refreshAll = () => {
    reloadPolicy();
    reloadServers();
    reloadCatalog();
  };

  const updatePolicy = async (
    patch: {
      allowPersonalServers?: boolean;
      requireApprovalForWrites?: boolean;
      allowSharedDelegation?: boolean;
      allowedOrigins?: string[];
      disabledCatalogIds?: string[];
    },
    savedOrigins = false,
  ) => {
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const next = await api.updateAdminMcpPolicy(patch);
      setPolicy(next);
      if (savedOrigins) {
        setOriginsDraft(next.allowedOrigins.join("\n"));
        setOriginsDirty(false);
      }
      reloadCatalog();
      setNotice("Workspace MCP policy updated.");
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setSaving(false);
    }
  };

  const toggleCatalogApp = (catalogId: string, enabled: boolean) => {
    const next = new Set(policy?.disabledCatalogIds ?? []);
    if (enabled) next.delete(catalogId);
    else next.add(catalogId);
    void updatePolicy({ disabledCatalogIds: [...next].sort() });
  };

  const connectCatalogFromAdmin = async (item: McpCatalogItemDto) => {
    setConnectingCatalogId(item.id);
    setError(null);
    setNotice(null);
    try {
      const srv = await api.connectMcpCatalog(item.id);
      setServersState((prev) => [srv, ...(prev ?? servers).filter((s) => s.id !== srv.id)]);
      reloadCatalog();
      if (item.authMode === "none") {
        setNotice(`${item.name} connected (${srv.tools.length} tools).`);
        setManaged({ id: srv.id, tab: "tools" });
        return;
      }
      const oauth = await api.startMcpOAuth(srv.id, {});
      if (oauth.mode === "oauth_redirect" && oauth.authorizeRedirectUrl) {
        if (navigateExternalUrl(oauth.authorizeRedirectUrl)) return;
      }
      setManaged({ id: srv.id, tab: "auth", hint: oauth.message ?? item.authHint });
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setConnectingCatalogId(null);
    }
  };

  const saveOrigins = () => {
    if (invalidOrigins.length > 0) {
      setError(`Invalid HTTPS origin: ${invalidOrigins[0]}. Use scheme + host only (no path).`);
      return;
    }
    const origins = originsDraft
      .split(/\r?\n/)
      .map((line) => line.trim().replace(/\/+$/, ""))
      .filter(Boolean);
    void updatePolicy({ allowedOrigins: origins }, true);
  };

  return (
    <>
      <PageHead
        title="Tools & MCP"
        description="Configure member page access, built-in & custom MCP servers, master skill.md, approvals, and pipelines."
        actions={
          onOpenTools ? (
            <Button
              variant="primary"
              size="sm"
              icon={<Icon name="external" size={14} />}
              onClick={onOpenTools}
            >
              Open Tools
            </Button>
          ) : (
            <a href="/tools" className="rai-btn rai-btn--primary rai-btn--sm">
              <Icon name="external" size={14} />
              Open Tools
            </a>
          )
        }
      />

      {managed ? null : (
        <div className="tl-tabs" role="tablist" aria-label="Admin tools sections">
          {ADMIN_TOOLS_TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              role="tab"
              aria-selected={tab === t.id}
              className={cx("tl-tab", tab === t.id && "is-selected")}
              onClick={() => setTab(t.id)}
            >
              {t.label}
            </button>
          ))}
        </div>
      )}

      {error ? (
        <p className="adm-live adm-live--danger" role="alert">
          {error}
        </p>
      ) : null}
      {notice ? (
        <output className="adm-live adm-live--ok" aria-live="polite">
          {notice}
        </output>
      ) : null}

      {tab === "approvals" && !managed ? (
        <ApprovalsPanel api={api} sharedServers={servers} />
      ) : tab === "pipelines" && !managed ? (
        <PipelinesPanel api={api} sharedServers={servers} />
      ) : (
        <>
          {managed ? null : <WorkspaceFeaturesCard api={api} />}

          {managed ? null : policyRes.kind === "loading" && !policy ? (
            <div className="tl-skel" aria-busy="true" aria-label="Loading workspace MCP policy" />
          ) : policyRes.kind === "error" && !policy ? (
            <div className="tl-banner tl-banner--err" role="alert">
              <span>{failureCopy(policyRes.reason)}</span>
              <Button size="sm" variant="ghost" onClick={reloadPolicy}>
                Retry
              </Button>
            </div>
          ) : policy ? (
            <>
              <div className="rule-grid">
                {RULE_DEFS.map((r) => (
                  <div key={r.key} className="rule">
                    <div>
                      <b>{r.label}</b>
                      <span>{r.hint}</span>
                    </div>
                    <Switch
                      checked={policy[r.key]}
                      disabled={saving || !policy.canManagePolicy}
                      label={r.label}
                      onCheckedChange={(on) => void updatePolicy({ [r.key]: on })}
                    />
                  </div>
                ))}
              </div>

              {catalog.length > 0 ? (
                <Card
                  headingLevel="h2"
                  title="Built-in MCP integrations"
                  description="Enable or disable workspace integrations, or connect them directly from Admin Console."
                >
                  <div className="adm-integ-list">
                    {catalog.map((item) => {
                      const enabled = !disabledSet.has(item.id);
                      const isConnected = Boolean(item.connectedServerId);
                      return (
                        <div key={item.id} className="adm-integ-row">
                          <div className="rule__lead">
                            <PixelIcon glyph={toPixelGlyph(item.glyph)} size={20} />
                            <div className="rule__lead-text">
                              <b>{item.name}</b>
                              <span className="adm-muted">{item.description}</span>
                            </div>
                          </div>
                          <span className="tl-card__actions">
                            {enabled ? (
                              isConnected && item.connectedServerId ? (
                                <Button
                                  size="sm"
                                  variant="ghost"
                                  onClick={() =>
                                    setManaged({
                                      id: item.connectedServerId as string,
                                      tab: "tools",
                                    })
                                  }
                                >
                                  Configure
                                </Button>
                              ) : (
                                <Button
                                  size="sm"
                                  variant="secondary"
                                  disabled={connectingCatalogId === item.id}
                                  onClick={() => void connectCatalogFromAdmin(item)}
                                >
                                  {connectingCatalogId === item.id ? "Connecting…" : "Connect"}
                                </Button>
                              )
                            ) : null}
                            <Switch
                              checked={enabled}
                              disabled={saving || !policy.canManagePolicy}
                              label={`${enabled ? "Disable" : "Enable"} ${item.name} integration`}
                              onCheckedChange={(on) => toggleCatalogApp(item.id, on)}
                            />
                          </span>
                        </div>
                      );
                    })}
                  </div>
                </Card>
              ) : null}

              <Card
                headingLevel="h2"
                title="Allowed MCP endpoint origins"
                description="Leave blank to allow any public HTTPS MCP origin, or list one HTTPS origin per line."
                actions={
                  <Button
                    size="sm"
                    variant="secondary"
                    disabled={
                      saving ||
                      !policy.canManagePolicy ||
                      !originsDirty ||
                      invalidOrigins.length > 0
                    }
                    onClick={saveOrigins}
                  >
                    {saving ? "Saving…" : "Save allowlist"}
                  </Button>
                }
              >
                <textarea
                  className="cmodal__input rai-mono tl-json-area"
                  rows={3}
                  name="allowedOrigins"
                  spellCheck={false}
                  aria-label="Allowed MCP endpoint origins"
                  placeholder={"https://mcp.linear.app\nhttps://api.githubcopilot.com…"}
                  disabled={saving || !policy.canManagePolicy}
                  value={originsDraft}
                  onChange={(e) => {
                    setOriginsDraft(e.target.value);
                    setOriginsDirty(true);
                  }}
                />
                {invalidOrigins.length > 0 ? (
                  <p className="adm-live adm-live--danger" role="alert">
                    Invalid origin: <span className="rai-mono">{invalidOrigins[0]}</span> (must be
                    https://host with no path).
                  </p>
                ) : null}
              </Card>
            </>
          ) : null}

          <AdminMcpServersCard
            api={api}
            servers={servers}
            loading={serversRes.kind === "loading"}
            policy={policy}
            managed={managed}
            onSelectManaged={setManaged}
            onServersChange={setServersState}
            onRefresh={refreshAll}
            onError={setError}
          />
        </>
      )}
    </>
  );
}
