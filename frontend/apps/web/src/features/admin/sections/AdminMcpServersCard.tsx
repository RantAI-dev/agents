import type { McpPolicyDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, Card, EmptyState, Icon, Modal } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf } from "../../../lib/resource";
import { ConnectServerForm } from "../../tools/ConnectServerForm";
import { McpServerDetail, type ServerDetailTab } from "../../tools/McpServerDetail";
import {
  connectServer,
  credentialLabel,
  disconnectServer,
  isToolDrifted,
  setServerEnabled,
  setToolDelegated,
  setToolPolicy,
  syncServer,
} from "../../tools/tools";

export interface AdminMcpServersCardProps {
  api: RantaiApi;
  servers: McpServerDto[];
  loading: boolean;
  policy: McpPolicyDto | null;
  managed: { id: string; tab: ServerDetailTab; hint?: string | null } | null;
  onSelectManaged: (
    next: { id: string; tab: ServerDetailTab; hint?: string | null } | null,
  ) => void;
  onServersChange: (next: McpServerDto[]) => void;
  onRefresh: () => void;
  onError: (msg: string | null) => void;
}

/** Admin Connected MCP Servers table + inline full-control McpServerDetail + Custom server modal. */
export function AdminMcpServersCard({
  api,
  servers,
  loading,
  policy,
  managed,
  onSelectManaged,
  onServersChange,
  onRefresh,
  onError,
}: AdminMcpServersCardProps) {
  const [creating, setCreating] = useState(false);
  const [busy, setBusy] = useState(false);
  const [syncingId, setSyncingId] = useState<string | null>(null);

  const managedServer = managed ? (servers.find((s) => s.id === managed.id) ?? null) : null;

  const runOp = async (change: () => Promise<McpServerDto[] | null>) => {
    setBusy(true);
    onError(null);
    try {
      const next = await change();
      if (next) onServersChange(next);
      return next !== null;
    } catch (err) {
      onError(failureOf(err).message);
      return false;
    } finally {
      setBusy(false);
    }
  };

  if (managedServer && managed) {
    return (
      <McpServerDetail
        api={api}
        mode="admin"
        server={managedServer}
        initialTab={managed.tab}
        authHint={managed.hint ?? null}
        busy={busy}
        syncing={syncingId === managedServer.id}
        onBack={() => onSelectManaged(null)}
        onSync={() => {
          setSyncingId(managedServer.id);
          void runOp(() => syncServer(api, servers, managedServer.id)).finally(() =>
            setSyncingId(null),
          );
        }}
        onToggleServer={(on) =>
          void runOp(() => setServerEnabled(api, servers, managedServer.id, on))
        }
        onToggleTool={(tool, on) =>
          void runOp(() => setToolDelegated(api, servers, managedServer.id, tool, on))
        }
        onPolicy={(tool, p) =>
          void runOp(() => setToolPolicy(api, servers, managedServer.id, tool, p))
        }
        onBulkPolicy={async (toolIds, p) => {
          await runOp(async () => {
            const updated = await api.updateMcpServer(managedServer.id, {
              toolUpdates: toolIds.map((toolId) => ({ toolId, approvalPolicy: p })),
            });
            return servers.map((s) => (s.id === managedServer.id ? updated : s));
          });
        }}
        onToolUpdated={(updated) =>
          onServersChange(
            servers.map((srv) =>
              srv.id === managedServer.id
                ? { ...srv, tools: srv.tools.map((t) => (t.id === updated.id ? updated : t)) }
                : srv,
            ),
          )
        }
        onServerUpdated={(updated) =>
          onServersChange(servers.map((srv) => (srv.id === updated.id ? updated : srv)))
        }
        onDelete={() => {
          void runOp(() => disconnectServer(api, servers, managedServer.id)).then((ok) => {
            if (ok) onSelectManaged(null);
          });
        }}
        onChanged={onRefresh}
      />
    );
  }

  return (
    <>
      <Card
        headingLevel="h2"
        title="Connected MCP servers"
        description="Configure global tool policies, master skill.md guidance, RBAC sharing, and delegations."
        actions={
          <span className="tl-card__actions">
            <Button
              size="sm"
              variant="primary"
              icon={<Icon name="plus" size={14} />}
              onClick={() => setCreating(true)}
            >
              Custom server
            </Button>
            <Button size="sm" variant="ghost" onClick={onRefresh}>
              Refresh
            </Button>
          </span>
        }
      >
        {loading && servers.length === 0 ? (
          <div className="tl-skel" aria-busy="true" aria-label="Loading connected servers" />
        ) : servers.length === 0 ? (
          <EmptyState
            icon="server"
            title="No MCP servers connected"
            description="Connect a built-in integration above or add a custom Streamable HTTP MCP server."
            action={
              <Button size="sm" variant="primary" onClick={() => setCreating(true)}>
                Connect custom server
              </Button>
            }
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
                          onClick={() => onSelectManaged({ id: s.id, tab: "tools" })}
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

      <Modal open={creating} onClose={() => setCreating(false)} title="Connect MCP server">
        <ConnectServerForm
          busy={busy}
          policy={policy}
          onCancel={() => setCreating(false)}
          onConnect={async (draft) => {
            let created: McpServerDto | null = null;
            const ok = await runOp(async () => {
              const next = await connectServer(api, servers, draft);
              if (next && next.length > servers.length) created = next[0] ?? null;
              return next;
            });
            if (ok) {
              setCreating(false);
              onRefresh();
              if (created) {
                onSelectManaged({ id: (created as McpServerDto).id, tab: "auth" });
              }
            }
            return ok;
          }}
        />
      </Modal>
    </>
  );
}
