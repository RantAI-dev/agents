import type { McpCatalogItemDto, McpPolicyDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, Card, EmptyState, Icon, PixelIcon, Switch } from "@rantai/ui";
import { useEffect, useMemo, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { toPixelGlyph } from "../../tools/McpCatalogGrid";
import { McpServerDetail } from "../../tools/McpServerDetail";
import {
  credentialLabel,
  disconnectServer,
  isToolDrifted,
  setServerEnabled,
  setToolDelegated,
  setToolPolicy,
  syncServer,
} from "../../tools/tools";
import { PageHead } from "./PageHead";
import { WorkspaceFeaturesCard } from "./WorkspaceFeaturesCard";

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

  const [policy, setPolicy] = useState<McpPolicyDto | null>(initialPolicy ?? null);
  const [originsDraft, setOriginsDraft] = useState(() =>
    (initialPolicy?.allowedOrigins ?? []).join("\n"),
  );
  const [originsDirty, setOriginsDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [managedServerId, setManagedServerId] = useState<string | null>(null);
  const [serverBusy, setServerBusy] = useState(false);
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [serversState, setServersState] = useState<McpServerDto[] | null>(initialServers ?? null);

  useEffect(() => {
    if (serversRes.kind === "ready") setServersState(serversRes.data.data);
  }, [serversRes]);

  useEffect(() => {
    if (policyRes.kind === "ready" && policyRes.data) {
      setPolicy(policyRes.data);
      if (!originsDirty) {
        setOriginsDraft(policyRes.data.allowedOrigins.join("\n"));
      }
    }
  }, [originsDirty, policyRes]);

  const servers = serversState ?? (serversRes.kind === "ready" ? serversRes.data.data : []);
  const managedServer = managedServerId
    ? (servers.find((s) => s.id === managedServerId) ?? null)
    : null;
  const runServerAdminOp = async (change: () => Promise<McpServerDto[] | null>) => {
    setServerBusy(true);
    setError(null);
    try {
      const next = await change();
      if (next) setServersState(next);
      reloadCatalog();
      return next !== null;
    } catch (err) {
      setError(failureOf(err).message);
      return false;
    } finally {
      setServerBusy(false);
    }
  };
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
        description="Control built-in MCP integrations, workspace approval floors, and allowed endpoints."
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

      {managedServer ? (
        <McpServerDetail
          api={api}
          mode="admin"
          server={managedServer}
          busy={serverBusy}
          syncing={syncingId === managedServer.id}
          onBack={() => setManagedServerId(null)}
          onSync={() => {
            setSyncingId(managedServer.id);
            void runServerAdminOp(() => syncServer(api, servers, managedServer.id)).finally(() =>
              setSyncingId(null),
            );
          }}
          onToggleServer={(on) =>
            void runServerAdminOp(() => setServerEnabled(api, servers, managedServer.id, on))
          }
          onToggleTool={(tool, on) =>
            void runServerAdminOp(() => setToolDelegated(api, servers, managedServer.id, tool, on))
          }
          onPolicy={(tool, p) =>
            void runServerAdminOp(() => setToolPolicy(api, servers, managedServer.id, tool, p))
          }
          onBulkPolicy={async (toolIds, p) => {
            await runServerAdminOp(async () => {
              const updated = await api.updateMcpServer(managedServer.id, {
                toolUpdates: toolIds.map((toolId) => ({ toolId, approvalPolicy: p })),
              });
              return servers.map((s) => (s.id === managedServer.id ? updated : s));
            });
          }}
          onToolUpdated={(updated) =>
            setServersState((prev) =>
              (prev ?? servers).map((srv) =>
                srv.id === managedServer.id
                  ? { ...srv, tools: srv.tools.map((t) => (t.id === updated.id ? updated : t)) }
                  : srv,
              ),
            )
          }
          onServerUpdated={(updated) =>
            setServersState((prev) =>
              (prev ?? servers).map((srv) => (srv.id === updated.id ? updated : srv)),
            )
          }
          onDelete={() => {
            void runServerAdminOp(() => disconnectServer(api, servers, managedServer.id)).then(
              (ok) => {
                if (ok) setManagedServerId(null);
              },
            );
          }}
          onChanged={() => {
            reloadServers();
            reloadCatalog();
          }}
        />
      ) : null}

      {managedServer ? null : <WorkspaceFeaturesCard api={api} />}

      {managedServer ? null : policyRes.kind === "loading" && !policy ? (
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
              description="Disabled integrations are hidden from members and blocked at dispatch time workspace-wide."
            >
              <div className="adm-integ-list">
                {catalog.map((item) => {
                  const enabled = !disabledSet.has(item.id);
                  return (
                    <div key={item.id} className="adm-integ-row">
                      <div className="rule__lead">
                        <PixelIcon glyph={toPixelGlyph(item.glyph)} size={20} />
                        <div className="rule__lead-text">
                          <b>{item.name}</b>
                          <span className="adm-muted">{item.description}</span>
                        </div>
                      </div>
                      <Switch
                        checked={enabled}
                        disabled={saving || !policy.canManagePolicy}
                        label={`${enabled ? "Disable" : "Enable"} ${item.name} integration`}
                        onCheckedChange={(on) => toggleCatalogApp(item.id, on)}
                      />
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
                  saving || !policy.canManagePolicy || !originsDirty || invalidOrigins.length > 0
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

      {managedServer ? null : (
        <Card
          headingLevel="h2"
          title="Connected MCP servers"
          description="Configure global tool policies, master skill.md guidance, RBAC sharing, and delegations."
          actions={
            <Button
              size="sm"
              variant="ghost"
              onClick={() => {
                reloadPolicy();
                reloadServers();
                reloadCatalog();
              }}
            >
              Refresh
            </Button>
          }
        >
          {serversRes.kind === "loading" && servers.length === 0 ? (
            <div className="tl-skel" aria-busy="true" aria-label="Loading connected servers" />
          ) : servers.length === 0 ? (
            <EmptyState
              icon="server"
              title="No MCP servers connected"
              description="Connect a built-in integration or custom MCP server from the Tools workspace."
            />
          ) : (
            <div className="adm-tbl-wrap" aria-label="Connected MCP servers table">
              <table className="adm-tbl">
                <thead>
                  <tr>
                    <th scope="col">Server</th>
                    <th scope="col">Endpoint</th>
                    <th scope="col">Credentials</th>
                    <th scope="col">Tools</th>
                    <th scope="col">Status</th>
                    <th scope="col">Actions</th>
                  </tr>
                </thead>
                <tbody>
                  {servers.map((s) => {
                    const drifted = s.tools.some(isToolDrifted);
                    return (
                      <tr key={s.id}>
                        <td>
                          <b>{s.name}</b>
                        </td>
                        <td className="rai-mono adm-tbl-url">{s.endpointUrl}</td>
                        <td>{credentialLabel(s.credentialMode)}</td>
                        <td>{s.tools.length}</td>
                        <td>
                          <Badge
                            tone={
                              !s.isEnabled
                                ? "neutral"
                                : drifted
                                  ? "warning"
                                  : s.lastSyncStatus === "error"
                                    ? "danger"
                                    : "success"
                            }
                            dot={s.isEnabled}
                          >
                            {!s.isEnabled
                              ? "Disabled"
                              : drifted
                                ? "Schema drift"
                                : s.lastSyncStatus === "error"
                                  ? "Sync error"
                                  : "Connected"}
                          </Badge>
                        </td>
                        <td>
                          <Button
                            size="sm"
                            variant="secondary"
                            onClick={() => setManagedServerId(s.id)}
                          >
                            Configure
                          </Button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          )}
        </Card>
      )}
    </>
  );
}
