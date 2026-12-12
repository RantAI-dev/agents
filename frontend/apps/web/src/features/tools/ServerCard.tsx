import type { McpServerDto, McpToolDto } from "@rantai/api-client";
import { Badge, Button, Icon, Segmented, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import { McpLogo } from "./McpLogo";
import {
  APPROVAL_POLICIES,
  type ApprovalPolicy,
  asApprovalPolicy,
  credentialLabel,
  isToolDrifted,
  shortPin,
} from "./tools";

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

/** Expandable MCP server card showing endpoint, sync state, and pinned tool policies. */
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
  const driftCount = server.tools.filter(isToolDrifted).length;
  const [toolsOpen, setToolsOpen] = useState(defaultToolsOpen || driftCount > 0);
  useEffect(() => {
    if (defaultToolsOpen) setToolsOpen(true);
  }, [defaultToolsOpen]);

  return (
    <li className="tl-card" id={`mcp-server-${server.id}`}>
      <div className="tl-card__head">
        <div className="tl-card__id">
          <span className="tl-tile" aria-hidden="true">
            <McpLogo endpointUrl={server.endpointUrl} />
          </span>
          <div className="tl-card__meta">
            <span className="tl-card__name">{server.name}</span>
            <span className="tl-card__url rai-mono">{server.endpointUrl}</span>
          </div>
        </div>
        <div className="tl-card__actions">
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
      </div>
      {server.lastSyncError ? (
        <p className="tl-error" role="alert">
          Last sync error: {server.lastSyncError}
        </p>
      ) : null}
      {toolsOpen ? (
        <div className="tl-pins">
          <h3 className="tl-subhead">Pinned tools</h3>
          {server.tools.length === 0 ? (
            <p className="tl-note">No tools synced yet. Sign in or click Sync tools.</p>
          ) : (
            <ul className="tl-pins__list">
              {server.tools.map((t) => {
                const drifted = isToolDrifted(t);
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
