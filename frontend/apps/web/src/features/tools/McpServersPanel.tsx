import type { McpCatalogItemDto, McpServerDto, McpToolDto } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, Segmented, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import { type OwnershipScope, filterByOwnership } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import { ConnectServerForm } from "./ConnectServerForm";
import { McpCatalogGrid } from "./McpCatalogGrid";
import { McpConnectionModal } from "./McpConnectionModal";
import { McpShareModal } from "./McpShareModal";
import { McpToolPlaygroundModal } from "./McpToolPlaygroundModal";
import {
  APPROVAL_POLICIES,
  type ApprovalPolicy,
  asApprovalPolicy,
  connectServer,
  credentialLabel,
  disconnectServer,
  filterServers,
  setServerEnabled,
  setToolDelegated,
  setToolPolicy,
  shortPin,
  syncServer,
} from "./tools";

export { ConnectServerForm };

export interface ServerCardProps {
  server: McpServerDto;
  busy: boolean;
  syncing?: boolean;
  defaultToolsOpen?: boolean;
  onSync?: () => void;
  onAuth?: () => void;
  onShare?: () => void;
  onInspectTool?: (tool: McpToolDto) => void;
  onToggle: (enabled: boolean) => void;
  onToggleTool: (tool: McpToolDto, enabled: boolean) => void;
  onPolicy: (tool: McpToolDto, policy: ApprovalPolicy) => void;
  onDelete: () => void;
}

export function ServerCard({
  server,
  busy,
  syncing = false,
  defaultToolsOpen = true,
  onSync,
  onAuth,
  onShare,
  onInspectTool,
  onToggle,
  onToggleTool,
  onPolicy,
  onDelete,
}: ServerCardProps) {
  const driftCount = server.tools.filter(
    (t) => t.catalogState === "drift" || t.approvedSchemaSha256 !== t.observedSchemaSha256,
  ).length;
  const [toolsOpen, setToolsOpen] = useState(defaultToolsOpen || driftCount > 0);
  useEffect(() => {
    if (defaultToolsOpen) setToolsOpen(true);
  }, [defaultToolsOpen]);

  return (
    <li className="tl-card" id={`mcp-server-${server.id}`}>
      <div className="tl-card__head">
        <span className="tl-tile" aria-hidden="true">
          <Icon name="server" size={15} />
        </span>
        <div className="tl-card__meta">
          <span className="tl-card__name">{server.name}</span>
          <span className="tl-card__url rai-mono">{server.endpointUrl}</span>
        </div>
        <Badge tone="neutral">{credentialLabel(server.credentialMode)}</Badge>
        {driftCount > 0 ? (
          <Badge tone="warning" dot>
            {driftCount} schema drift
          </Badge>
        ) : server.lastSyncStatus === "error" ? (
          <Badge tone="danger" dot>
            Sync failed
          </Badge>
        ) : server.lastSyncStatus === "ok" ? (
          <Badge tone="success" dot>
            Connected · {server.tools.length} tools
          </Badge>
        ) : null}
        {onAuth ? (
          <Button
            size="sm"
            variant="secondary"
            disabled={busy}
            aria-label={`Sign in to ${server.name}`}
            onClick={onAuth}
          >
            Sign in / Auth
          </Button>
        ) : null}
        {onSync ? (
          <Button
            size="sm"
            variant="ghost"
            disabled={busy || syncing}
            aria-label={`Sync tools for ${server.name}`}
            onClick={onSync}
          >
            {syncing ? "Syncing…" : "Sync tools"}
          </Button>
        ) : null}
        {onShare && server.canManageAccess ? (
          <Button
            size="sm"
            variant="ghost"
            disabled={busy}
            aria-label={`Share ${server.name}`}
            onClick={onShare}
          >
            Share
          </Button>
        ) : null}
        <Button
          size="sm"
          variant="ghost"
          aria-expanded={toolsOpen}
          onClick={() => setToolsOpen((o) => !o)}
        >
          {toolsOpen ? "Hide tools" : `Tools (${server.tools.length})`}
        </Button>
        <Switch
          checked={server.isEnabled}
          disabled={busy}
          label={`${server.isEnabled ? "Disable" : "Enable"} ${server.name}`}
          onCheckedChange={onToggle}
        />
        <Button
          size="sm"
          variant="ghost"
          disabled={busy}
          aria-label={`Delete ${server.name}`}
          onClick={onDelete}
        >
          Remove
        </Button>
      </div>
      {server.lastSyncError ? (
        <p className="tl-error" role="alert">
          Last sync error: {server.lastSyncError}
        </p>
      ) : null}
      {toolsOpen ? (
        <div className="tl-pins">
          <span className="tl-eyebrow">Pinned tools</span>
          {server.tools.length === 0 ? (
            <p className="tl-note">No tools synced yet. Sign in or click Sync tools.</p>
          ) : (
            <ul className="tl-pins__list">
              {server.tools.map((t) => {
                const drifted =
                  t.catalogState === "drift" ||
                  (Boolean(t.approvedSchemaSha256) &&
                    Boolean(t.observedSchemaSha256) &&
                    t.approvedSchemaSha256 !== t.observedSchemaSha256);
                const removed = t.catalogState === "removed";
                return (
                  <li key={t.id} className="tl-pin">
                    <span className="tl-pin__name rai-mono">{t.toolName}</span>
                    {t.description ? <span className="tl-pin__desc">{t.description}</span> : null}
                    {removed ? (
                      <Badge tone="danger" dot>
                        Removed
                      </Badge>
                    ) : drifted ? (
                      <Badge tone="warning" dot>
                        Drift
                      </Badge>
                    ) : null}
                    <span className="tl-pin__sha rai-mono" title={t.schemaSha256}>
                      <Icon name="lock" size={11} />
                      {shortPin(t.schemaSha256)}
                    </span>
                    {onInspectTool ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busy}
                        aria-label={`Configure and test ${t.toolName}`}
                        onClick={() => onInspectTool(t)}
                      >
                        {drifted ? "Review drift" : "Test"}
                      </Button>
                    ) : null}
                    <Segmented
                      className="tl-policy"
                      label={`Approval policy for ${t.toolName}`}
                      options={APPROVAL_POLICIES}
                      value={asApprovalPolicy(t.approvalPolicy)}
                      onChange={(policy) => {
                        if (!busy) onPolicy(t, policy);
                      }}
                    />
                    <span className="tl-pin__switch">
                      <span className="tl-pin__label">Delegated</span>
                      <Switch
                        checked={t.isDelegatedEnabled}
                        disabled={busy || !server.isEnabled}
                        label={`Delegated approval for ${t.toolName}`}
                        onCheckedChange={(on) => onToggleTool(t, on)}
                      />
                    </span>
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      ) : null}
    </li>
  );
}

/** Simplified MCP Servers hub: 1-click built-in integrations + OAuth auto-redirect + custom servers. */
export function McpServersPanel({
  api,
  defaultConnecting = false,
  initialQuery = "",
  ownershipScope = "all",
}: {
  api: RantaiApi;
  defaultConnecting?: boolean;
  initialQuery?: string;
  ownershipScope?: OwnershipScope;
}) {
  const [resource, reloadServers] = useResource(() => api.listMcpServers(), api);
  const [catalogRes, reloadCatalog] = useResource(() => api.listMcpCatalog(), api);
  const [policyRes] = useResource(() => api.getMcpPolicy(), api);
  const [servers, setServers] = useState<McpServerDto[] | null>(null);
  const [connecting, setConnecting] = useState(defaultConnecting);
  const [connectingCatalogId, setConnectingCatalogId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [expandedServerId, setExpandedServerId] = useState<string | null>(null);
  const [oauthNotice, setOauthNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState(initialQuery);
  const [confirming, setConfirming] = useState<McpServerDto | null>(null);
  const [authModal, setAuthModal] = useState<{
    server: McpServerDto;
    hint?: string | null;
  } | null>(null);
  const [shareServer, setShareServer] = useState<McpServerDto | null>(null);
  const [inspectTarget, setInspectTarget] = useState<{
    server: McpServerDto;
    tool: McpToolDto;
  } | null>(null);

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
      setExpandedServerId(connectedId);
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

  const refreshAll = () => {
    reloadServers();
    reloadCatalog();
  };

  const run = async (change: () => Promise<McpServerDto[] | null>): Promise<boolean> => {
    setBusy(true);
    try {
      const next = await change();
      if (next) setServers(next);
      setError(null);
      reloadCatalog();
      return next !== null;
    } catch (err) {
      setError(failureOf(err).message);
      return false;
    } finally {
      setBusy(false);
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
        return;
      }
      const oauth = await api.startMcpOAuth(srv.id, {});
      if (oauth.mode === "oauth_redirect" && oauth.authorizeRedirectUrl) {
        window.location.assign(oauth.authorizeRedirectUrl);
        return;
      }
      setAuthModal({ server: srv, hint: oauth.message ?? item.authHint });
      reloadCatalog();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setConnectingCatalogId(null);
    }
  };

  const handleManage = (serverId: string) => {
    setExpandedServerId(serverId);
    const el = document.getElementById(`mcp-server-${serverId}`);
    el?.scrollIntoView({ behavior: "smooth", block: "nearest" });
  };

  return (
    <section className="tl-section" aria-label="MCP servers">
      <div className="tl-section__head">
        <label className="tl-search tl-search--grow">
          <Icon name="search" size={14} />
          <input
            type="search"
            placeholder="Search integrations, servers, and tools"
            aria-label="Search servers and tools"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <Button
          size="sm"
          variant="secondary"
          icon={<Icon name="plus" size={14} />}
          onClick={() => setConnecting(true)}
        >
          Custom server
        </Button>
      </div>

      {oauthNotice ? <p className="tl-ok">{oauthNotice}</p> : null}
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}

      <McpCatalogGrid
        items={filteredCatalog}
        connectingId={connectingCatalogId}
        busy={busy}
        onConnect={(item) => void handleCatalogConnect(item)}
        onManage={handleManage}
      />

      <Modal open={connecting} onClose={() => setConnecting(false)} title="Connect MCP server">
        <ConnectServerForm
          busy={busy}
          policy={policyRes.kind === "ready" ? policyRes.data : null}
          onCancel={() => setConnecting(false)}
          onConnect={async (draft) => {
            const ok = await run(() => connectServer(api, list, draft));
            if (ok) setConnecting(false);
            return ok;
          }}
        />
      </Modal>

      <div className="tl-section__head">
        <span className="tl-eyebrow">Connected servers ({shown.length})</span>
      </div>

      {resource.kind === "loading" ? <p className="tl-note">Loading servers…</p> : null}
      {resource.kind === "error" ? <p className="tl-note">{failureCopy(resource.reason)}</p> : null}
      {resource.kind === "ready" && list.length === 0 ? (
        <p className="tl-note">Pick an integration above to connect in one click.</p>
      ) : null}
      {list.length > 0 && shown.length === 0 ? (
        <p className="tl-note">
          {query.trim()
            ? `No servers or tools match “${query.trim()}”.`
            : "No MCP servers in this view."}
        </p>
      ) : null}

      <ul className="tl-cards">
        {shown.map((s) => (
          <ServerCard
            key={s.id}
            server={s}
            busy={busy}
            syncing={syncingId === s.id}
            defaultToolsOpen={expandedServerId === s.id}
            onAuth={() => setAuthModal({ server: s })}
            onShare={() => setShareServer(s)}
            onInspectTool={(tool) => setInspectTarget({ server: s, tool })}
            onSync={() => {
              setSyncingId(s.id);
              void run(() => syncServer(api, list, s.id)).finally(() => setSyncingId(null));
            }}
            onToggle={(on) => void run(() => setServerEnabled(api, list, s.id, on))}
            onToggleTool={(tool, on) => void run(() => setToolDelegated(api, list, s.id, tool, on))}
            onPolicy={(tool, policy) =>
              void run(() => setToolPolicy(api, list, s.id, tool, policy))
            }
            onDelete={() => setConfirming(s)}
          />
        ))}
      </ul>

      {authModal ? (
        <McpConnectionModal
          api={api}
          server={authModal.server}
          hint={authModal.hint ?? null}
          onClose={() => setAuthModal(null)}
          onChanged={refreshAll}
        />
      ) : null}
      {shareServer ? (
        <McpShareModal
          api={api}
          server={shareServer}
          onClose={() => setShareServer(null)}
          onChanged={refreshAll}
        />
      ) : null}
      {inspectTarget ? (
        <McpToolPlaygroundModal
          api={api}
          server={inspectTarget.server}
          tool={inspectTarget.tool}
          onClose={() => setInspectTarget(null)}
          onToolUpdated={(updated) => {
            setServers((prev) =>
              (prev ?? []).map((srv) =>
                srv.id === inspectTarget.server.id
                  ? { ...srv, tools: srv.tools.map((t) => (t.id === updated.id ? updated : t)) }
                  : srv,
              ),
            );
            setInspectTarget((cur) => (cur ? { ...cur, tool: updated } : null));
          }}
        />
      ) : null}
      <Modal
        open={confirming !== null}
        onClose={() => setConfirming(null)}
        title="Remove MCP server?"
      >
        <p className="tl-confirm">
          <b>{confirming?.name}</b> and its synced tools will be removed. You can reconnect it
          anytime.
        </p>
        <div className="tl-form__actions">
          <Button size="sm" onClick={() => setConfirming(null)}>
            Cancel
          </Button>
          <Button
            size="sm"
            variant="danger"
            disabled={busy}
            onClick={() => {
              const target = confirming;
              if (!target) return;
              void run(() => disconnectServer(api, list, target.id)).then(() =>
                setConfirming(null),
              );
            }}
          >
            {busy ? "Removing…" : "Remove"}
          </Button>
        </div>
      </Modal>
    </section>
  );
}
