import type { McpServerDto, McpToolDto } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, Segmented, SelectMenu, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import { type OwnershipScope, filterByOwnership } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import {
  APPROVAL_POLICIES,
  type ApprovalPolicy,
  CREDENTIAL_MODES,
  EMPTY_SERVER_DRAFT,
  type ServerDraft,
  asApprovalPolicy,
  connectServer,
  credentialLabel,
  disconnectServer,
  filterServers,
  serverRequest,
  setServerEnabled,
  setToolDelegated,
  setToolPolicy,
  shortPin,
  syncServer,
} from "./tools";

export function ConnectServerForm({
  busy,
  onConnect,
  onCancel,
}: {
  busy: boolean;
  onConnect: (draft: ServerDraft) => Promise<boolean>;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<ServerDraft>(EMPTY_SERVER_DRAFT);
  const set = (patch: Partial<ServerDraft>) => setDraft((d) => ({ ...d, ...patch }));
  return (
    <form
      className="cmodal"
      aria-label="Connect MCP server"
      onSubmit={(event) => {
        event.preventDefault();
        void onConnect(draft).then((ok) => {
          if (ok) setDraft(EMPTY_SERVER_DRAFT);
        });
      }}
    >
      <div className="cmodal__grid2">
        <label className="cmodal__field">
          <span>Name</span>
          <input
            className="cmodal__input"
            value={draft.name}
            placeholder="Linear"
            onChange={(e) => set({ name: e.target.value })}
          />
        </label>
        <label className="cmodal__field">
          <span>Endpoint URL</span>
          <input
            className="cmodal__input rai-mono"
            value={draft.endpointUrl}
            placeholder="https://mcp.example.com/mcp"
            onChange={(e) => set({ endpointUrl: e.target.value })}
          />
        </label>
        <div className="cmodal__field">
          <span>Credentials</span>
          <SelectMenu
            ariaLabel="Credentials"
            value={draft.credentialMode}
            options={CREDENTIAL_MODES}
            onChange={(credentialMode) => set({ credentialMode })}
          />
        </div>
        <label className="cmodal__field">
          <span>Tool name (optional)</span>
          <input
            className="cmodal__input rai-mono"
            value={draft.toolName}
            placeholder="search_issues"
            onChange={(e) => set({ toolName: e.target.value })}
          />
        </label>
      </div>
      <label className="cmodal__field">
        <span>Tool description (optional)</span>
        <input
          className="cmodal__input"
          value={draft.toolDescription}
          onChange={(e) => set({ toolDescription: e.target.value })}
        />
      </label>
      <div className="cmodal__actions">
        <Button size="sm" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          size="sm"
          variant="primary"
          type="submit"
          disabled={busy || serverRequest(draft) === null}
        >
          Connect
        </Button>
      </div>
    </form>
  );
}

export interface ServerCardProps {
  server: McpServerDto;
  busy: boolean;
  syncing?: boolean;
  onSync?: () => void;
  onToggle: (enabled: boolean) => void;
  onToggleTool: (tool: McpToolDto, enabled: boolean) => void;
  onPolicy: (tool: McpToolDto, policy: ApprovalPolicy) => void;
  onDelete: () => void;
}

export function ServerCard({
  server,
  busy,
  syncing = false,
  onSync,
  onToggle,
  onToggleTool,
  onPolicy,
  onDelete,
}: ServerCardProps) {
  return (
    <li className="tl-card">
      <div className="tl-card__head">
        <span className="tl-tile" aria-hidden="true">
          <Icon name="server" size={15} />
        </span>
        <div className="tl-card__meta">
          <span className="tl-card__name">{server.name}</span>
          <span className="tl-card__url rai-mono">{server.endpointUrl}</span>
        </div>
        <Badge tone="neutral">{credentialLabel(server.credentialMode)}</Badge>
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
          Delete
        </Button>
      </div>
      <div className="tl-pins">
        <span className="tl-eyebrow">Pinned tools</span>
        {server.tools.length === 0 ? (
          <p className="tl-note">No tools pinned on this server.</p>
        ) : (
          <ul className="tl-pins__list">
            {server.tools.map((t) => (
              <li key={t.id} className="tl-pin">
                <span className="tl-pin__name rai-mono">{t.toolName}</span>
                {t.description ? <span className="tl-pin__desc">{t.description}</span> : null}
                <span className="tl-pin__sha rai-mono" title={t.schemaSha256}>
                  <Icon name="lock" size={11} />
                  {shortPin(t.schemaSha256)}
                </span>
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
            ))}
          </ul>
        )}
      </div>
    </li>
  );
}

/** MCP servers: connect by URL, enable/disable, and per-tool delegated approval with schema pins. */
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
  const [resource] = useResource(() => api.listMcpServers(), api);
  const [servers, setServers] = useState<McpServerDto[] | null>(null);
  const [connecting, setConnecting] = useState(defaultConnecting);
  const [busy, setBusy] = useState(false);
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState(initialQuery);
  const [confirming, setConfirming] = useState<McpServerDto | null>(null);

  useEffect(() => {
    if (resource.kind === "ready") setServers(resource.data.data);
  }, [resource]);

  const list = servers ?? [];
  const scoped = filterByOwnership(list, ownershipScope);
  const shown = filterServers(scoped, query);
  const run = async (change: () => Promise<McpServerDto[] | null>): Promise<boolean> => {
    setBusy(true);
    try {
      const next = await change();
      if (next) setServers(next);
      setError(null);
      return next !== null;
    } catch (err) {
      setError(failureOf(err).message);
      return false;
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="tl-section" aria-label="MCP servers">
      <div className="tl-section__head">
        <span className="tl-eyebrow">Connected MCP servers</span>
        <Button
          size="sm"
          variant="primary"
          icon={<Icon name="plus" size={14} />}
          onClick={() => setConnecting(true)}
        >
          Connect MCP server
        </Button>
      </div>
      <Modal open={connecting} onClose={() => setConnecting(false)} title="Connect MCP server">
        <ConnectServerForm
          busy={busy}
          onCancel={() => setConnecting(false)}
          onConnect={async (draft) => {
            const ok = await run(() => connectServer(api, list, draft));
            if (ok) setConnecting(false);
            return ok;
          }}
        />
      </Modal>
      {list.length > 0 ? (
        <label className="tl-search">
          <Icon name="search" size={14} />
          <input
            type="search"
            placeholder="Search servers and tools"
            aria-label="Search servers and tools"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
      ) : null}
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}
      {resource.kind === "loading" ? <p className="tl-note">Loading servers…</p> : null}
      {resource.kind === "error" ? <p className="tl-note">{failureCopy(resource.reason)}</p> : null}
      {resource.kind === "ready" && list.length === 0 ? (
        <p className="tl-note">No MCP servers connected yet.</p>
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
      <Modal
        open={confirming !== null}
        onClose={() => setConfirming(null)}
        title="Delete MCP server?"
      >
        <p className="tl-confirm">
          <b>{confirming?.name}</b> and its pinned tools will be removed. Agents using these tools
          lose them.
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
            {busy ? "Deleting…" : "Delete"}
          </Button>
        </div>
      </Modal>
    </section>
  );
}
