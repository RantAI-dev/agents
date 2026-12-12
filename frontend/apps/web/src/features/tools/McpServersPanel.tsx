import type { McpCatalogItemDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon, Modal, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import { type OwnershipScope, filterByOwnership } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import { type Resource, failureCopy, failureOf, useResource } from "../../lib/resource";
import { ConnectServerForm } from "./ConnectServerForm";
import { McpCatalogGrid } from "./McpCatalogGrid";
import { McpLogo } from "./McpLogo";
import { McpServerDetail, type ServerDetailTab } from "./McpServerDetail";
import { ServerCard, type ServerCardProps } from "./ServerCard";
import {
  connectServer,
  credentialLabel,
  disconnectServer,
  filterServers,
  isToolDrifted,
  navigateExternalUrl,
  setServerEnabled,
  setToolDelegated,
  setToolPolicy,
  syncServer,
} from "./tools";

export { ConnectServerForm, ServerCard, type ServerCardProps };

/** Master-Detail MCP Servers hub: 1-click integrations + scannable rows + Server Detail view. */
export function McpServersPanel({
  api,
  defaultConnecting = false,
  initialQuery = "",
  ownershipScope = "all",
  sharedServers,
  onServersChanged,
}: {
  api: RantaiApi;
  defaultConnecting?: boolean;
  initialQuery?: string;
  ownershipScope?: OwnershipScope;
  sharedServers?: Resource<{ data: McpServerDto[]; nextCursor?: string | null }>;
  onServersChanged?: () => void;
}) {
  const [localServersRes, reloadLocalServers] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve({ data: [] as McpServerDto[] }) : api.listMcpServers(),
    Boolean(sharedServers),
  );
  const resource = sharedServers ?? localServersRes;
  const reloadServers = onServersChanged ?? reloadLocalServers;

  const [catalogRes, reloadCatalog] = useResource(() => api.listMcpCatalog(), api);
  const [policyRes] = useResource(() => api.getMcpPolicy(), api);

  const [servers, setServers] = useState<McpServerDto[] | null>(null);
  const [connecting, setConnecting] = useState(defaultConnecting);
  const [connectingCatalogId, setConnectingCatalogId] = useState<string | null>(null);
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [selected, setSelected] = useState<{
    id: string;
    tab: ServerDetailTab;
    hint?: string | null;
  } | null>(null);
  const [oauthNotice, setOauthNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState(initialQuery);

  useEffect(() => {
    if (resource.kind === "ready") setServers(resource.data.data);
  }, [resource]);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const params = new URLSearchParams(window.location.search);
    const connectedId = params.get("mcp_connected");
    const oauthErr = params.get("mcp_oauth_error");
    if (!connectedId && !oauthErr) return;
    if (connectedId) {
      setOauthNotice("Connected and synced your MCP tools.");
      setSelected({ id: connectedId, tab: "tools" });
      reloadServers();
      reloadCatalog();
    } else if (oauthErr) {
      setError(`OAuth sign-in did not complete (${oauthErr}). Try connecting again.`);
    }
    params.delete("mcp_connected");
    params.delete("mcp_oauth_error");
    const clean = params.toString();
    const nextUrl = `${window.location.pathname}${clean ? `?${clean}` : ""}`;
    window.history.replaceState(null, "", nextUrl);
  }, [reloadCatalog, reloadServers]);

  const list = servers ?? [];
  const catalog = catalogRes.kind === "ready" ? catalogRes.data.data : [];
  const q = query.trim().toLowerCase();
  const filteredCatalog = q
    ? catalog.filter(
        (c) => c.name.toLowerCase().includes(q) || c.description.toLowerCase().includes(q),
      )
    : catalog;
  const scoped = filterByOwnership(list, ownershipScope);
  const shown = filterServers(scoped, query);

  const withBusy = async <T,>(id: string, fn: () => Promise<T>): Promise<T> => {
    setBusyIds((prev) => new Set(prev).add(id));
    try {
      return await fn();
    } finally {
      setBusyIds((prev) => {
        const next = new Set(prev);
        next.delete(id);
        return next;
      });
    }
  };

  const runServerOp = async (
    id: string,
    change: () => Promise<McpServerDto[] | null>,
  ): Promise<boolean> => {
    try {
      const next = await withBusy(id, change);
      if (next) setServers(next);
      setError(null);
      reloadCatalog();
      return next !== null;
    } catch (err) {
      setError(failureOf(err).message);
      return false;
    }
  };

  const handleCatalogConnect = async (item: McpCatalogItemDto) => {
    setConnectingCatalogId(item.id);
    setError(null);
    setOauthNotice(null);
    try {
      const srv = await api.connectMcpCatalog(item.id);
      setServers((prev) => [srv, ...(prev ?? []).filter((s) => s.id !== srv.id)]);
      if (item.authMode === "none") {
        setOauthNotice(`${item.name} connected (${srv.tools.length} tools).`);
        reloadCatalog();
        setSelected({ id: srv.id, tab: "tools" });
        return;
      }
      const oauth = await api.startMcpOAuth(srv.id, {});
      if (oauth.mode === "oauth_redirect" && oauth.authorizeRedirectUrl) {
        if (navigateExternalUrl(oauth.authorizeRedirectUrl)) return;
      }
      setSelected({ id: srv.id, tab: "auth", hint: oauth.message ?? item.authHint });
      reloadCatalog();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setConnectingCatalogId(null);
    }
  };

  const selectedServer = selected ? (list.find((s) => s.id === selected.id) ?? null) : null;
  const allowCustom = policyRes.kind !== "ready" || policyRes.data.allowPersonalServers;

  const toggleUserEnabled = (server: McpServerDto, enabled: boolean) =>
    void runServerOp(server.id, async () => {
      const updated = await api.updateMyMcpPreferences(server.id, { isEnabled: enabled });
      return list.map((s) => (s.id === server.id ? updated : s));
    });

  const toggleUserTool = (server: McpServerDto, toolId: string, enabled: boolean) =>
    void runServerOp(server.id, async () => {
      const cur = new Set(server.userDisabledToolIds ?? []);
      if (enabled) cur.delete(toolId);
      else cur.add(toolId);
      const updated = await api.updateMyMcpPreferences(server.id, {
        disabledToolIds: [...cur],
      });
      return list.map((s) => (s.id === server.id ? updated : s));
    });

  if (selectedServer && selected) {
    const busy = busyIds.has(selectedServer.id);
    return (
      <section className="tl-section" aria-label={`MCP server ${selectedServer.name}`}>
        {oauthNotice && selectedServer.lastSyncStatus !== "error" ? (
          <output className="tl-banner tl-banner--ok" aria-live="polite">
            {oauthNotice}
          </output>
        ) : oauthNotice && selectedServer.lastSyncStatus === "error" ? (
          <output className="tl-banner tl-banner--ok" aria-live="polite">
            Signed in to {selectedServer.name}. Initial tool sync failed — retry below.
          </output>
        ) : null}
        {error ? (
          <p className="tl-error" role="alert">
            {error}
          </p>
        ) : null}
        <McpServerDetail
          api={api}
          mode="user"
          server={selectedServer}
          initialTab={selected.tab}
          authHint={selected.hint ?? null}
          busy={busy}
          syncing={syncingId === selectedServer.id}
          onBack={() => setSelected(null)}
          onSync={() => {
            setSyncingId(selectedServer.id);
            void runServerOp(selectedServer.id, () =>
              syncServer(api, list, selectedServer.id),
            ).finally(() => setSyncingId(null));
          }}
          onToggleServer={(on) =>
            void runServerOp(selectedServer.id, () =>
              setServerEnabled(api, list, selectedServer.id, on),
            )
          }
          onToggleTool={(tool, on) =>
            void runServerOp(selectedServer.id, () =>
              setToolDelegated(api, list, selectedServer.id, tool, on),
            )
          }
          onToggleUserTool={(tool, on) => toggleUserTool(selectedServer, tool.id, on)}
          onPolicy={(tool, policy) =>
            void runServerOp(selectedServer.id, () =>
              setToolPolicy(api, list, selectedServer.id, tool, policy),
            )
          }
          onBulkPolicy={async (toolIds, policy) => {
            await runServerOp(selectedServer.id, async () => {
              const updated = await api.updateMcpServer(selectedServer.id, {
                toolUpdates: toolIds.map((toolId) => ({ toolId, approvalPolicy: policy })),
              });
              return list.map((s) => (s.id === selectedServer.id ? updated : s));
            });
          }}
          onToolUpdated={(updated) =>
            setServers((prev) =>
              (prev ?? []).map((srv) =>
                srv.id === selectedServer.id
                  ? { ...srv, tools: srv.tools.map((t) => (t.id === updated.id ? updated : t)) }
                  : srv,
              ),
            )
          }
          onServerUpdated={(updated) =>
            setServers((prev) => (prev ?? []).map((srv) => (srv.id === updated.id ? updated : srv)))
          }
          onDelete={() => {
            void runServerOp(selectedServer.id, () =>
              disconnectServer(api, list, selectedServer.id),
            ).then((ok) => {
              if (ok) setSelected(null);
            });
          }}
          onChanged={() => {
            reloadServers();
            reloadCatalog();
          }}
        />
      </section>
    );
  }

  return (
    <section className="tl-section" aria-label="MCP servers">
      <div className="tl-toolbar">
        <label className="tl-search">
          <Icon name="search" size={14} />
          <input
            type="search"
            placeholder="Search integrations, servers, and tools"
            aria-label="Search servers and tools"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        {allowCustom ? (
          <Button
            size="sm"
            variant="secondary"
            icon={<Icon name="plus" size={14} />}
            onClick={() => setConnecting(true)}
          >
            Custom server
          </Button>
        ) : null}
      </div>

      {oauthNotice ? (
        <output className="tl-banner tl-banner--ok" aria-live="polite">
          {oauthNotice}
        </output>
      ) : null}
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}

      <McpCatalogGrid
        items={filteredCatalog}
        loading={catalogRes.kind === "loading"}
        connectingId={connectingCatalogId}
        busy={connectingCatalogId !== null}
        onConnect={(item) => void handleCatalogConnect(item)}
      />

      <Modal open={connecting} onClose={() => setConnecting(false)} title="Connect MCP server">
        <ConnectServerForm
          busy={busyIds.has("__create__")}
          policy={policyRes.kind === "ready" ? policyRes.data : null}
          onCancel={() => setConnecting(false)}
          onConnect={async (draft) => {
            let created: McpServerDto | null = null;
            const ok = await runServerOp("__create__", async () => {
              const next = await connectServer(api, list, draft);
              if (next && next.length > list.length) created = next[0] ?? null;
              return next;
            });
            if (ok) {
              setConnecting(false);
              if (created) {
                setSelected({ id: (created as McpServerDto).id, tab: "auth" });
              }
            }
            return ok;
          }}
        />
      </Modal>

      <div className="tl-section__head">
        <h2 className="tl-heading">Connected servers ({shown.length})</h2>
      </div>

      {resource.kind === "loading" && list.length === 0 ? (
        <div className="tl-cards" aria-busy="true" aria-label="Loading connected servers">
          <div className="tl-skel" />
          <div className="tl-skel" />
        </div>
      ) : null}
      {resource.kind === "error" ? (
        <div className="tl-banner tl-banner--err" role="alert">
          <span>{failureCopy(resource.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reloadServers}>
            Retry
          </Button>
        </div>
      ) : null}
      {resource.kind === "ready" && list.length === 0 ? (
        <EmptyState
          icon="server"
          title="No connected MCP servers"
          description="Pick a built-in integration above to sign in with one click, or connect any custom Streamable HTTP server."
          action={
            <Button size="sm" variant="secondary" onClick={() => setConnecting(true)}>
              Connect custom server
            </Button>
          }
        />
      ) : null}
      {list.length > 0 && shown.length === 0 ? (
        <p className="tl-note">
          {query.trim()
            ? `No servers or tools match “${query.trim()}”.`
            : "No MCP servers in this view."}
        </p>
      ) : null}

      <ul className="tl-cards">
        {shown.map((s) => {
          const driftCount = s.tools.filter(isToolDrifted).length;
          const catalogItem = catalog.find((c) => c.connectedServerId === s.id) ?? null;
          const needsAuth =
            catalogItem?.connectionStatus === "needs_auth" ||
            catalogItem?.connectionStatus === "needs_reauth";
          const rowBusy =
            busyIds.has(s.id) || (catalogItem !== null && connectingCatalogId === catalogItem.id);
          return (
            <li key={s.id} className="tl-card" id={`mcp-server-${s.id}`}>
              <div className="tl-card__head">
                <div className="tl-card__id">
                  <span className="tl-tile" aria-hidden="true">
                    <McpLogo endpointUrl={s.endpointUrl} />
                  </span>
                  <div className="tl-card__meta">
                    <span className="tl-card__name">{s.name}</span>
                    <span className="tl-card__url rai-mono">
                      {s.endpointUrl} · {credentialLabel(s.credentialMode)}
                    </span>
                  </div>
                </div>
                <div className="tl-card__actions">
                  {needsAuth ? (
                    <Badge tone="warning" dot>
                      Sign in required
                    </Badge>
                  ) : driftCount > 0 ? (
                    <Badge tone="warning" dot>
                      {driftCount} schema drift
                    </Badge>
                  ) : s.lastSyncStatus === "error" ? (
                    <Badge tone="danger" dot>
                      Sync failed
                    </Badge>
                  ) : s.lastSyncStatus === "ok" ? (
                    <Badge tone="success" dot>
                      {s.tools.length} {s.tools.length === 1 ? "tool" : "tools"}
                    </Badge>
                  ) : (
                    <Badge tone="neutral">Needs setup</Badge>
                  )}
                  <Switch
                    checked={s.isGlobal ? s.userEnabled !== false : s.isEnabled}
                    disabled={rowBusy || (Boolean(s.isGlobal) && !s.isEnabled)}
                    label={
                      s.isGlobal
                        ? `${s.userEnabled !== false ? "Deactivate" : "Activate"} ${s.name} for my chats`
                        : `${s.isEnabled ? "Disable" : "Enable"} ${s.name}`
                    }
                    onCheckedChange={(on) =>
                      s.isGlobal
                        ? toggleUserEnabled(s, on)
                        : void runServerOp(s.id, () => setServerEnabled(api, list, s.id, on))
                    }
                  />
                  {needsAuth && catalogItem ? (
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={rowBusy}
                      aria-label={`Sign in to ${s.name}`}
                      onClick={() => void handleCatalogConnect(catalogItem)}
                    >
                      {connectingCatalogId === catalogItem.id ? "Connecting…" : "Sign in"}
                    </Button>
                  ) : null}
                  <Button
                    size="sm"
                    variant={!needsAuth && driftCount > 0 ? "primary" : "secondary"}
                    disabled={rowBusy}
                    aria-label={`Manage ${s.name}`}
                    onClick={() =>
                      setSelected({
                        id: s.id,
                        tab:
                          !needsAuth && (s.lastSyncStatus === "ok" || s.tools.length > 0)
                            ? "tools"
                            : "auth",
                      })
                    }
                  >
                    {!needsAuth && driftCount > 0 ? "Review drift" : "Manage"}
                  </Button>
                </div>
              </div>
              {s.lastSyncError && !needsAuth ? (
                <p className="tl-error" role="alert">
                  Last sync error: {s.lastSyncError}
                </p>
              ) : null}
            </li>
          );
        })}
      </ul>
    </section>
  );
}
