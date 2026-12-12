import type { McpServerDto, McpToolDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon, Segmented, Switch, cx } from "@rantai/ui";
import { useEffect, useMemo, useState } from "react";
import { ResourceSharePanel } from "../../components/ResourceSharePanel";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { McpAuthPanel } from "./McpConnectionModal";
import { McpDelegationsSection } from "./McpDelegationsSection";
import { McpLogo } from "./McpLogo";
import { McpToolPlaygroundModal } from "./McpToolPlaygroundModal";
import {
  APPROVAL_POLICIES,
  type ApprovalPolicy,
  asApprovalPolicy,
  credentialLabel,
  humanizeEnum,
  isToolDrifted,
  shortPin,
} from "./tools";

export type ServerDetailTab = "tools" | "auth" | "access" | "settings";

const DETAIL_TABS: readonly { id: ServerDetailTab; label: string }[] = [
  { id: "tools", label: "Tools" },
  { id: "auth", label: "Authentication" },
  { id: "access", label: "Access" },
  { id: "settings", label: "Settings" },
];

export interface McpServerDetailProps {
  api: RantaiApi;
  server: McpServerDto;
  /** `user` hides global admin governance on workspace-global servers; `admin` exposes full control. */
  mode?: "user" | "admin";
  /** `embedded` hides the inner Back button and title when the host console renders a breadcrumb. */
  chrome?: "standalone" | "embedded";
  initialTab?: ServerDetailTab;
  authHint?: string | null;
  busy: boolean;
  syncing: boolean;
  onBack: () => void;
  onSync: () => void;
  onToggleServer: (enabled: boolean) => void;
  onToggleTool: (tool: McpToolDto, enabled: boolean) => void;
  onToggleUserTool?: (tool: McpToolDto, enabled: boolean) => void;
  onPolicy: (tool: McpToolDto, policy: ApprovalPolicy) => void;
  onBulkPolicy: (toolIds: string[], policy: ApprovalPolicy) => Promise<void>;
  onToolUpdated: (tool: McpToolDto) => void;
  onServerUpdated?: (server: McpServerDto) => void;
  onDelete: () => void;
  onChanged: () => void;
}

/** Focused Master-Detail server workspace (member personal view vs admin global governance). */
export function McpServerDetail({
  api,
  server,
  mode = "user",
  chrome = "standalone",
  initialTab = "tools",
  authHint = null,
  busy,
  syncing,
  onBack,
  onSync,
  onToggleServer,
  onToggleTool,
  onToggleUserTool,
  onPolicy,
  onBulkPolicy,
  onToolUpdated,
  onServerUpdated,
  onDelete,
  onChanged,
}: McpServerDetailProps) {
  const isGlobal = Boolean(server.isGlobal);
  const canGovern = mode === "admin" || !isGlobal;
  const visibleTabs = DETAIL_TABS.filter((t) => {
    if (t.id === "access") return canGovern && Boolean(server.canManageAccess);
    if (t.id === "settings") return canGovern;
    return true;
  });
  const safeInitial: ServerDetailTab = visibleTabs.some((t) => t.id === initialTab)
    ? initialTab
    : "tools";

  const [tab, setTab] = useState<ServerDetailTab>(safeInitial);
  const [toolQuery, setToolQuery] = useState("");
  const [selectedIds, setSelectedIds] = useState<ReadonlySet<string>>(() => new Set());
  const [inspectTool, setInspectTool] = useState<McpToolDto | null>(null);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [skillDraft, setSkillDraft] = useState(server.skillMd ?? "");
  const [savingSkill, setSavingSkill] = useState(false);
  const [skillNotice, setSkillNotice] = useState<string | null>(null);
  const [skillError, setSkillError] = useState<string | null>(null);

  useEffect(() => {
    setSkillDraft(server.skillMd ?? "");
  }, [server.skillMd]);

  const driftCount = server.tools.filter(isToolDrifted).length;
  const userDisabledSet = useMemo(
    () => new Set(server.userDisabledToolIds ?? []),
    [server.userDisabledToolIds],
  );
  const filteredTools = useMemo(() => {
    const q = toolQuery.trim().toLowerCase();
    if (!q) return server.tools;
    return server.tools.filter(
      (t) =>
        t.toolName.toLowerCase().includes(q) || (t.description ?? "").toLowerCase().includes(q),
    );
  }, [server.tools, toolQuery]);

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const applyBulk = async (policy: ApprovalPolicy) => {
    if (selectedIds.size === 0) return;
    await onBulkPolicy([...selectedIds], policy);
    setSelectedIds(new Set());
  };

  const saveSkillMd = async () => {
    setSavingSkill(true);
    setSkillError(null);
    setSkillNotice(null);
    try {
      const updated = await api.updateMcpServer(server.id, { skillMd: skillDraft });
      onServerUpdated?.(updated);
      onChanged();
      setSkillNotice("Master skill.md saved. New agent profiles will inherit this guidance.");
    } catch (err) {
      setSkillError(failureOf(err).message);
    } finally {
      setSavingSkill(false);
    }
  };

  return (
    <div className="tl-detail">
      <div className="tl-detail__top">
        <div className="tl-card__id">
          {chrome === "standalone" ? (
            <Button
              size="sm"
              variant="ghost"
              icon={<Icon name="chevron-left" size={14} />}
              onClick={onBack}
            >
              Back
            </Button>
          ) : null}
          <span className="tl-tile" aria-hidden="true">
            <McpLogo endpointUrl={server.endpointUrl} />
          </span>
          <div className="tl-card__meta">
            {chrome === "standalone" ? <h2 className="tl-heading">{server.name}</h2> : null}
            <span className="tl-card__url rai-mono">{server.endpointUrl}</span>
          </div>
        </div>
        <div className="tl-card__actions">
          <Badge tone="neutral">
            {isGlobal ? "Workspace integration" : credentialLabel(server.credentialMode)}
          </Badge>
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
          <Button size="sm" variant="secondary" disabled={busy || syncing} onClick={onSync}>
            {syncing ? "Syncing…" : "Sync tools"}
          </Button>
        </div>
      </div>

      {server.lastSyncError ? (
        <div className="tl-banner tl-banner--err" role="alert">
          <span>Last sync error: {server.lastSyncError}</span>
          <Button size="sm" variant="ghost" disabled={busy || syncing} onClick={onSync}>
            Retry sync
          </Button>
        </div>
      ) : null}

      <div className="tl-detail__tabs" role="tablist" aria-label={`${server.name} sections`}>
        {visibleTabs.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            aria-selected={tab === t.id}
            className={cx("tl-tab", tab === t.id && "is-selected")}
            onClick={() => setTab(t.id)}
          >
            {t.label}
            {t.id === "tools" ? ` (${server.tools.length})` : ""}
          </button>
        ))}
      </div>

      {tab === "tools" ? (
        <div className="tl-detail__pane" role="tabpanel">
          {!canGovern && server.skillMd ? (
            <details className="tl-disclosure">
              <summary>Built-in skill.md guidance (managed by workspace admin)</summary>
              <div className="tl-disclosure__body">
                <pre className="tl-pre rai-mono">{server.skillMd}</pre>
              </div>
            </details>
          ) : null}
          {server.tools.length === 0 ? (
            <EmptyState
              icon="wrench"
              title="No tools synced yet"
              description="Sign in on the Authentication tab or run Sync tools to discover upstream capabilities."
              action={
                <span className="tl-card__actions">
                  <Button size="sm" variant="primary" onClick={() => setTab("auth")}>
                    Set up sign-in
                  </Button>
                  <Button size="sm" variant="secondary" disabled={busy || syncing} onClick={onSync}>
                    Sync tools
                  </Button>
                </span>
              }
            />
          ) : (
            <>
              <div className="tl-toolbar">
                <label className="tl-search">
                  <Icon name="search" size={14} />
                  <input
                    type="search"
                    placeholder={`Search ${server.tools.length} tools`}
                    aria-label={`Search tools on ${server.name}`}
                    value={toolQuery}
                    onChange={(e) => setToolQuery(e.target.value)}
                  />
                </label>
                {canGovern && filteredTools.length > 1 ? (
                  <Button
                    size="sm"
                    variant="ghost"
                    onClick={() =>
                      setSelectedIds(
                        selectedIds.size === filteredTools.length
                          ? new Set()
                          : new Set(filteredTools.map((t) => t.id)),
                      )
                    }
                  >
                    {selectedIds.size === filteredTools.length ? "Clear selection" : "Select all"}
                  </Button>
                ) : null}
              </div>

              {canGovern && selectedIds.size > 0 ? (
                <section className="tl-bulk-bar" aria-label="Bulk tool policy actions">
                  <span>{selectedIds.size} selected</span>
                  <span className="tl-card__actions">
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={busy}
                      onClick={() => void applyBulk("automatic")}
                    >
                      Set Automatic
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={busy}
                      onClick={() => void applyBulk("ask")}
                    >
                      Set Ask
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={busy}
                      onClick={() => void applyBulk("disabled")}
                    >
                      Set Disabled
                    </Button>
                  </span>
                </section>
              ) : null}

              <ul className="tl-pins__list">
                {filteredTools.map((t) => {
                  const drifted = isToolDrifted(t);
                  const removed = t.catalogState === "removed";
                  const classification = t.capabilityClassification ?? "unknown";
                  const userToolActive = !userDisabledSet.has(t.id);
                  const adminBlocked = t.approvalPolicy === "disabled" || removed;
                  return (
                    <li key={t.id} className="tl-pin">
                      {canGovern ? (
                        <input
                          type="checkbox"
                          className="tl-tool-check"
                          checked={selectedIds.has(t.id)}
                          aria-label={`Select ${t.toolName}`}
                          onChange={() => toggleSelect(t.id)}
                        />
                      ) : null}
                      <span className="tl-pin__name rai-mono">{t.toolName}</span>
                      {t.description ? <span className="tl-pin__desc">{t.description}</span> : null}
                      <Badge
                        tone={
                          classification === "read_only"
                            ? "success"
                            : classification === "destructive"
                              ? "danger"
                              : "warning"
                        }
                      >
                        {humanizeEnum(classification)}
                      </Badge>
                      {removed ? (
                        <Badge tone="danger" dot>
                          Removed
                        </Badge>
                      ) : drifted ? (
                        <Badge tone="warning" dot>
                          Drift
                        </Badge>
                      ) : null}
                      {canGovern ? (
                        <>
                          <span className="tl-pin__sha rai-mono" title={t.schemaSha256}>
                            <Icon name="lock" size={11} />
                            {shortPin(t.schemaSha256)}
                          </span>
                          <Button
                            size="sm"
                            variant={drifted ? "primary" : "ghost"}
                            disabled={busy}
                            aria-label={`Configure and test ${t.toolName}`}
                            onClick={() => setInspectTool(t)}
                          >
                            {drifted ? "Review drift" : "Inspect & Test"}
                          </Button>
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
                        </>
                      ) : (
                        <>
                          <Badge tone="neutral">
                            {t.approvalPolicy === "automatic"
                              ? "Auto"
                              : t.approvalPolicy === "disabled"
                                ? "Disabled by admin"
                                : "Ask before run"}
                          </Badge>
                          <span className="tl-pin__switch">
                            <span className="tl-pin__label">Active</span>
                            <Switch
                              checked={userToolActive && !adminBlocked}
                              disabled={busy || adminBlocked || !onToggleUserTool}
                              label={`Enable ${t.toolName} for my chats`}
                              onCheckedChange={(on) => onToggleUserTool?.(t, on)}
                            />
                          </span>
                        </>
                      )}
                    </li>
                  );
                })}
              </ul>
            </>
          )}
        </div>
      ) : null}

      {tab === "auth" ? (
        <div className="tl-detail__pane" role="tabpanel">
          <McpAuthPanel api={api} server={server} hint={authHint} onChanged={onChanged} />
        </div>
      ) : null}

      {tab === "access" && canGovern && server.canManageAccess ? (
        <div className="tl-detail__pane" role="tabpanel">
          <ResourceSharePanel
            description="Can view lets members run tools (using their own credentials when personal). Can edit allows syncing and tool policies. Admin approves schema changes and manages access."
            canManageAccess={Boolean(server.canManageAccess)}
            loadGrants={() => api.listMcpServerGrants(server.id)}
            loadDirectory={() => api.listMcpServerShareDirectory(server.id)}
            upsertGrant={(body) => api.upsertMcpServerGrant(server.id, body)}
            deleteGrant={(principalId) => api.deleteMcpServerGrant(server.id, principalId)}
            onChanged={onChanged}
          />
          {server.credentialMode === "shared_individual" ? (
            <McpDelegationsSection api={api} server={server} />
          ) : null}
        </div>
      ) : null}

      {tab === "settings" && canGovern ? (
        <div className="tl-detail__pane" role="tabpanel">
          <div className="tl-card">
            <div className="tl-card__head">
              <div className="tl-card__meta">
                <span className="tl-card__name">Master skill.md guidance</span>
                <span className="tl-note">
                  Default instructions injected whenever this MCP is active in Chat, and copied into
                  each Agent&apos;s MCP Profile as its starting template.
                </span>
              </div>
              <Button
                size="sm"
                variant="primary"
                disabled={savingSkill || skillDraft === (server.skillMd ?? "")}
                onClick={() => void saveSkillMd()}
              >
                {savingSkill ? "Saving…" : "Save skill.md"}
              </Button>
            </div>
            <textarea
              className="cmodal__input rai-mono tl-json-area"
              rows={7}
              aria-label={`Master skill.md for ${server.name}`}
              placeholder="Write instructions on how models should use this MCP server…"
              value={skillDraft}
              onChange={(e) => setSkillDraft(e.target.value)}
            />
            {skillNotice ? (
              <output className="tl-ok" aria-live="polite">
                {skillNotice}
              </output>
            ) : null}
            {skillError ? (
              <p className="tl-error" role="alert">
                {skillError}
              </p>
            ) : null}
          </div>

          <div className="tl-card">
            <div className="tl-card__head">
              <div className="tl-card__meta">
                <span className="tl-card__name">Server enabled</span>
                <span className="tl-note">
                  When disabled, agents and pipelines cannot invoke tools from {server.name}.
                </span>
              </div>
              <Switch
                checked={server.isEnabled}
                disabled={busy}
                label={`${server.isEnabled ? "Disable" : "Enable"} ${server.name}`}
                onCheckedChange={onToggleServer}
              />
            </div>
          </div>

          <div className="tl-card">
            <div className="tl-card__head">
              <div className="tl-card__meta">
                <span className="tl-card__name">Remove server</span>
                <span className="tl-note">
                  Removes {server.name} and its synced tool pins from this workspace. You can
                  reconnect anytime.
                </span>
              </div>
              {confirmRemove ? (
                <span className="tl-card__actions">
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busy}
                    onClick={() => setConfirmRemove(false)}
                  >
                    Cancel
                  </Button>
                  <Button size="sm" variant="danger" disabled={busy} onClick={onDelete}>
                    {busy ? "Removing…" : `Remove ${server.name}`}
                  </Button>
                </span>
              ) : (
                <Button
                  size="sm"
                  variant="danger"
                  disabled={busy}
                  aria-label={`Delete ${server.name}`}
                  onClick={() => setConfirmRemove(true)}
                >
                  Remove server
                </Button>
              )}
            </div>
          </div>
        </div>
      ) : null}

      {inspectTool ? (
        <McpToolPlaygroundModal
          api={api}
          server={server}
          tool={inspectTool}
          onClose={() => setInspectTool(null)}
          onToolUpdated={(updated) => {
            onToolUpdated(updated);
            setInspectTool(updated);
          }}
        />
      ) : null}
    </div>
  );
}
