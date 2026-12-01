import type {
  McpGrantDto,
  McpServerDto,
  McpShareDirectoryEntryDto,
  RantaiApi,
} from "@rantai/api-client";
import { Button, Icon, Modal } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import { type ProjectAccessRole, initialFrom, roleLabel } from "../projects/projectHelpers";

export interface McpShareModalProps {
  api: RantaiApi;
  server: McpServerDto;
  onClose: () => void;
  onChanged: () => void;
}

const ROLES: readonly ProjectAccessRole[] = ["view", "edit", "admin"];

/** Enterprise RBAC sharing modal for MCP servers: teammates, groups (org units), and workspace. */
export function McpShareModal({ api, server, onClose, onChanged }: McpShareModalProps) {
  const [grants, setGrants] = useState<McpGrantDto[]>([]);
  const [tenantId, setTenantId] = useState<string | null>(null);
  const [directory, setDirectory] = useState<McpShareDirectoryEntryDto[]>([]);
  const [query, setQuery] = useState("");
  const [inviteRole, setInviteRole] = useState<ProjectAccessRole>("view");
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(
    async (showLoading = false) => {
      if (showLoading) setLoading(true);
      try {
        const [gRes, dRes] = await Promise.all([
          api.listMcpServerGrants(server.id),
          api.listMcpServerShareDirectory(server.id),
        ]);
        setGrants(gRes.data);
        setTenantId(gRes.tenantId);
        setDirectory(dRes.data);
      } catch {
        setError("Couldn't load sharing settings.");
      } finally {
        setLoading(false);
      }
    },
    [api, server.id],
  );

  useEffect(() => {
    void load(true);
  }, [load]);

  const tenantGrant = grants.find((g) => g.principalKind === "tenant") ?? null;
  const memberGrants = grants
    .filter((g) => g.principalKind !== "tenant")
    .sort((a, b) => Number(b.isOwner) - Number(a.isOwner));

  const existingIds = new Set(memberGrants.map((g) => `${g.principalKind}:${g.principalId}`));
  const needle = query.trim().toLowerCase();
  const suggestions = directory
    .filter((e) => !existingIds.has(`${e.kind}:${e.id}`))
    .filter((e) =>
      needle ? `${e.label} ${e.secondary ?? ""}`.toLowerCase().includes(needle) : true,
    )
    .slice(0, 6);

  const upsert = async (body: {
    principalKind: "user" | "org_unit" | "tenant";
    principalId?: string;
    email?: string;
    accessLevel: ProjectAccessRole;
  }) => {
    setBusy(true);
    setError(null);
    try {
      await api.upsertMcpServerGrant(server.id, body);
      setQuery("");
      await load();
      onChanged();
    } catch {
      setError("Couldn't update MCP server access.");
    } finally {
      setBusy(false);
    }
  };

  const revoke = async (principalId: string) => {
    setBusy(true);
    setError(null);
    try {
      await api.deleteMcpServerGrant(server.id, principalId);
      await load();
      onChanged();
    } catch {
      setError("Couldn't remove access.");
    } finally {
      setBusy(false);
    }
  };

  const submitInvite = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = query.trim();
    if (!trimmed) return;
    const match = suggestions[0];
    if (match && !trimmed.includes("@")) {
      await upsert({
        principalKind: match.kind === "org_unit" ? "org_unit" : "user",
        principalId: match.id,
        accessLevel: inviteRole,
      });
      return;
    }
    await upsert({ principalKind: "user", email: trimmed, accessLevel: inviteRole });
  };

  return (
    <Modal open onClose={onClose} title={`Share "${server.name}"`} className="pw-modal--narrow">
      <p className="pw-modal-desc">
        <strong>Can view</strong> lets members call tools (using their own credentials when
        personal). <strong>Can edit</strong> allows syncing and tool policies.{" "}
        <strong>Admin</strong> approves schema drift and manages access.
      </p>

      {server.canManageAccess ? (
        <form className="cmodal" onSubmit={(e) => void submitInvite(e)}>
          <div className="pw-share-bar">
            <input
              className="cmodal__input pw-share-bar__input"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Invite a teammate by email or pick a group…"
              aria-label="Invite user or group"
            />
            <select
              className="pw-share-select pw-share-bar__select"
              aria-label="Invite access level"
              value={inviteRole}
              onChange={(e) => setInviteRole(e.target.value as ProjectAccessRole)}
            >
              {ROLES.map((r) => (
                <option key={r} value={r}>
                  {roleLabel(r)}
                </option>
              ))}
            </select>
            <Button type="submit" size="sm" variant="primary" disabled={busy || !query.trim()}>
              Share
            </Button>
          </div>
          {needle && suggestions.length > 0 ? (
            <ul className="pw-share-suggest" aria-label="Matching people and groups">
              {suggestions.map((entry) => (
                <li key={`${entry.kind}:${entry.id}`}>
                  <button
                    type="button"
                    className="pw-share-suggest__btn"
                    disabled={busy}
                    onClick={() =>
                      void upsert({
                        principalKind: entry.kind === "org_unit" ? "org_unit" : "user",
                        principalId: entry.id,
                        accessLevel: inviteRole,
                      })
                    }
                  >
                    <Icon name={entry.kind === "org_unit" ? "users" : "user"} size={14} />
                    <span>{entry.label}</span>
                    {entry.secondary ? (
                      <span className="pw-share-suggest__sub">{entry.secondary}</span>
                    ) : null}
                  </button>
                </li>
              ))}
            </ul>
          ) : null}
        </form>
      ) : null}

      {error ? (
        <p className="pw-error" role="alert">
          {error}
        </p>
      ) : null}

      {loading ? (
        <p className="pw-empty-note">Loading access…</p>
      ) : (
        <div className="pw-share-list">
          {memberGrants.map((grant) => (
            <div key={`${grant.principalKind}:${grant.principalId}`} className="pw-share-row">
              <span className="pw-share-avatar" aria-hidden="true">
                {grant.principalKind === "org_unit" ? (
                  <Icon name="users" size={14} />
                ) : (
                  initialFrom(grant.label)
                )}
              </span>
              <div className="pw-share-row__info">
                <span className="pw-share-row__name">{grant.label}</span>
                {grant.email ? <span className="pw-share-row__sub">{grant.email}</span> : null}
              </div>
              {grant.isOwner || !server.canManageAccess ? (
                <span className="pw-share-badge">
                  {grant.isOwner ? "Owner" : roleLabel(grant.accessLevel)}
                </span>
              ) : (
                <div className="pw-share-row__acts">
                  <select
                    className="pw-share-select"
                    aria-label={`Access for ${grant.label}`}
                    value={grant.accessLevel}
                    disabled={busy}
                    onChange={(e) =>
                      void upsert({
                        principalKind: grant.principalKind === "org_unit" ? "org_unit" : "user",
                        principalId: grant.principalId,
                        accessLevel: e.target.value as ProjectAccessRole,
                      })
                    }
                  >
                    {ROLES.map((r) => (
                      <option key={r} value={r}>
                        {roleLabel(r)}
                      </option>
                    ))}
                  </select>
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busy}
                    aria-label={`Remove ${grant.label}`}
                    onClick={() => void revoke(grant.principalId)}
                  >
                    <Icon name="x" size={14} />
                  </Button>
                </div>
              )}
            </div>
          ))}

          {server.canManageAccess && tenantId ? (
            <div className="pw-share-row pw-share-row--ws">
              <span className="pw-share-avatar" aria-hidden="true">
                <Icon name="globe" size={14} />
              </span>
              <div className="pw-share-row__info">
                <span className="pw-share-row__name">Everyone in workspace</span>
                <span className="pw-share-row__sub">
                  {tenantGrant
                    ? `All members have "${roleLabel(tenantGrant.accessLevel)}" access`
                    : "Only invited people and groups can access"}
                </span>
              </div>
              <select
                className="pw-share-select"
                aria-label="Workspace-wide access"
                value={tenantGrant ? tenantGrant.accessLevel : "none"}
                disabled={busy}
                onChange={(e) => {
                  const val = e.target.value;
                  if (val === "none") {
                    if (tenantGrant) void revoke(tenantGrant.principalId);
                  } else {
                    void upsert({
                      principalKind: "tenant",
                      principalId: tenantId,
                      accessLevel: val as ProjectAccessRole,
                    });
                  }
                }}
              >
                <option value="none">No access</option>
                <option value="view">Can view</option>
                <option value="edit">Can edit</option>
              </select>
            </div>
          ) : null}
        </div>
      )}
    </Modal>
  );
}
