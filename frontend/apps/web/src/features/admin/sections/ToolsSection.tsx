import type { McpPolicyDto, McpServerDto } from "@rantai/api-client";
import { Badge, Button, Card, Icon, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { PageHead } from "./PageHead";

const RULE_DEFS = [
  {
    key: "allowPersonalServers" as const,
    label: "Personal tools",
    hint: "Members can connect their own personal MCP servers for private use.",
  },
  {
    key: "requireApprovalForWrites" as const,
    label: "Ask before acting",
    hint: "Sending, posting, or editing outside RantAI always requires human approval.",
  },
  {
    key: "allowSharedDelegation" as const,
    label: "Shared sign-ins",
    hint: "Let builders delegate a shared individual MCP sign-in to approved teammates.",
  },
];

function credentialSummary(mode: string): string {
  switch (mode) {
    case "personal":
      return "Personal";
    case "shared_individual":
      return "Shared (delegated)";
    case "tenant_service":
      return "Workspace service";
    default:
      return mode;
  }
}

export function ToolsSection({
  api,
  initialPolicy,
  initialServers,
}: {
  api: RantaiApi;
  initialPolicy?: McpPolicyDto;
  initialServers?: McpServerDto[];
}) {
  const [policyRes, reloadPolicy] = useResource(() => api.getAdminMcpPolicy(), api);
  const [serversRes, reloadServers] = useResource(() => api.listMcpServers(), api);
  const [policy, setPolicy] = useState<McpPolicyDto | null>(initialPolicy ?? null);
  const [originsDraft, setOriginsDraft] = useState(() =>
    (initialPolicy?.allowedOrigins ?? []).join("\n"),
  );
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (policyRes.kind === "ready") {
      setPolicy(policyRes.data);
      setOriginsDraft(policyRes.data.allowedOrigins.join("\n"));
    }
  }, [policyRes]);

  const servers = serversRes.kind === "ready" ? serversRes.data.data : (initialServers ?? []);

  const updatePolicy = async (patch: {
    allowPersonalServers?: boolean;
    requireApprovalForWrites?: boolean;
    allowSharedDelegation?: boolean;
    allowedOrigins?: string[];
  }) => {
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const next = await api.updateAdminMcpPolicy(patch);
      setPolicy(next);
      setOriginsDraft(next.allowedOrigins.join("\n"));
      setNotice("Workspace MCP policy updated.");
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setSaving(false);
    }
  };

  const saveOrigins = () => {
    const origins = originsDraft
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    void updatePolicy({ allowedOrigins: origins });
  };

  return (
    <>
      <PageHead
        title="Tools & MCP"
        description="Choose which MCP servers people can connect and enforce workspace approval rules."
        actions={
          <a href="/" className="rai-btn rai-btn--primary rai-btn--sm">
            <Icon name="plus" size={15} />
            Manage in workspace
          </a>
        }
      />
      {error ? (
        <p className="adm-err" role="alert">
          {error}
        </p>
      ) : null}
      {notice ? <p className="adm-ok">{notice}</p> : null}

      {policyRes.kind === "loading" && !policy ? (
        <p className="adm-muted">Loading workspace MCP policy…</p>
      ) : policyRes.kind === "error" && !policy ? (
        <p className="adm-err">{failureCopy(policyRes.reason)}</p>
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

          <Card
            title="Allowed MCP endpoint origins"
            actions={
              <Button
                size="sm"
                variant="secondary"
                disabled={saving || !policy.canManagePolicy}
                onClick={saveOrigins}
              >
                {saving ? "Saving…" : "Save allowlist"}
              </Button>
            }
          >
            <p className="adm-muted">
              Leave blank to allow any public HTTPS MCP origin, or list one origin per line (for
              example <span className="rai-mono">https://mcp.linear.app</span>).
            </p>
            <textarea
              className="field__area rai-mono"
              rows={3}
              aria-label="Allowed MCP endpoint origins"
              placeholder="https://mcp.linear.app&#10;https://api.githubcopilot.com"
              disabled={saving || !policy.canManagePolicy}
              value={originsDraft}
              onChange={(e) => setOriginsDraft(e.target.value)}
            />
          </Card>
        </>
      ) : null}

      <Card
        title="Connected MCP servers"
        actions={
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              reloadPolicy();
              reloadServers();
            }}
          >
            Refresh
          </Button>
        }
      >
        {serversRes.kind === "loading" && servers.length === 0 ? (
          <p className="adm-muted">Loading connected servers…</p>
        ) : servers.length === 0 ? (
          <p className="adm-muted">No MCP servers connected in this workspace yet.</p>
        ) : (
          <table className="adm-tbl">
            <thead>
              <tr>
                <th>Server</th>
                <th>Endpoint</th>
                <th>Credentials</th>
                <th>Tools</th>
                <th>Status</th>
              </tr>
            </thead>
            <tbody>
              {servers.map((s) => {
                const drifted = s.tools.some(
                  (t) =>
                    t.catalogState === "drift" || t.approvedSchemaSha256 !== t.observedSchemaSha256,
                );
                return (
                  <tr key={s.id}>
                    <td>
                      <b>{s.name}</b>
                    </td>
                    <td className="rai-mono">{s.endpointUrl}</td>
                    <td>{credentialSummary(s.credentialMode)}</td>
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
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </Card>
    </>
  );
}
