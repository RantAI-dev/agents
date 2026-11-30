import type {
  ProjectDetailDto,
  ProjectGrantDto,
  ProjectShareDirectoryEntryDto,
  RantaiApi,
} from "@rantai/api-client";
import { Button, Icon, Modal } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import { type ProjectAccessRole, initialFrom, roleLabel } from "./projectHelpers";

export interface ProjectShareModalProps {
  api: RantaiApi;
  project: ProjectDetailDto;
  onClose: () => void;
  onChanged: () => void;
}

const ROLES: readonly ProjectAccessRole[] = ["view", "edit", "admin"];

/** Enterprise RBAC sharing modal for Projects: users, org-unit groups (Group Projects), and workspace. */
export function ProjectShareModal({ api, project, onClose, onChanged }: ProjectShareModalProps) {
  const [grants, setGrants] = useState<ProjectGrantDto[]>([]);
  const [directory, setDirectory] = useState<ProjectShareDirectoryEntryDto[]>([]);
  const [query, setQuery] = useState("");
  const [inviteRole, setInviteRole] = useState<ProjectAccessRole>("edit");
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(
    async (showLoading = false) => {
      if (showLoading) setLoading(true);
      try {
        const [gRes, dRes] = await Promise.all([
          api.listProjectGrants(project.id),
          api.listProjectShareDirectory(project.id),
        ]);
        setGrants(gRes.data);
        setDirectory(dRes.data);
      } catch {
        setError("Couldn't load sharing settings.");
      } finally {
        setLoading(false);
      }
    },
    [api, project.id],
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
      await api.upsertProjectGrant(project.id, body);
      setQuery("");
      await load();
      onChanged();
    } catch {
      setError("Couldn't update project access.");
    } finally {
      setBusy(false);
    }
  };

  const revoke = async (principalId: string) => {
    setBusy(true);
    setError(null);
    try {
      await api.deleteProjectGrant(project.id, principalId);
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
    <Modal open onClose={onClose} title={`Share "${project.name}"`} className="pw-modal--narrow">
      <p className="pw-modal-desc">
        Shared members get the same <strong>Instructions</strong> and <strong>Context</strong>{" "}
        (files, notes, and linked KBs). Individual chats and personal memories remain private.
      </p>

      {project.canManageAccess ? (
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
            <Button
              variant="primary"
              size="md"
              className="pw-share-bar__btn"
              type="submit"
              disabled={busy || !query.trim()}
            >
              Share
            </Button>
          </div>
          {needle && suggestions.length > 0 ? (
            <div className="pw-share-list" style={{ margin: 0 }}>
              {suggestions.map((entry) => (
                <div key={`${entry.kind}:${entry.id}`} className="pw-share-row">
                  <div className="pw-share-row__who">
                    <span className="pw-share-avatar">
                      {entry.kind === "org_unit" ? (
                        <Icon name="users" size={14} />
                      ) : (
                        initialFrom(entry.label)
                      )}
                    </span>
                    <div className="pw-share-row__text">
                      <span className="pw-share-row__name">{entry.label}</span>
                      <span className="pw-share-row__sub">
                        {entry.kind === "org_unit"
                          ? "Group (Org Unit)"
                          : (entry.secondary ?? "User")}
                      </span>
                    </div>
                  </div>
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={busy}
                    onClick={() =>
                      void upsert({
                        principalKind: entry.kind === "org_unit" ? "org_unit" : "user",
                        principalId: entry.id,
                        accessLevel: inviteRole,
                      })
                    }
                  >
                    Add
                  </Button>
                </div>
              ))}
            </div>
          ) : null}
        </form>
      ) : null}

      {error ? (
        <p className="cmodal__error" role="alert">
          {error}
        </p>
      ) : null}

      <div className="pw-share-list">
        <div className="pw-share-row">
          <div className="pw-share-row__who">
            <span className="pw-share-avatar">
              <Icon name={tenantGrant ? "globe" : "lock"} size={14} />
            </span>
            <div className="pw-share-row__text">
              <span className="pw-share-row__name">General access</span>
              <span className="pw-share-row__sub">
                {tenantGrant
                  ? `Anyone in workspace (${roleLabel(tenantGrant.accessLevel)})`
                  : "Restricted to invited people & groups"}
              </span>
            </div>
          </div>
          {project.canManageAccess ? (
            <select
              className="pw-share-select"
              aria-label="Workspace access"
              disabled={busy}
              value={tenantGrant ? tenantGrant.accessLevel : "private"}
              onChange={(e) => {
                const v = e.target.value;
                if (v === "private") {
                  if (tenantGrant) void revoke(tenantGrant.principalId);
                } else {
                  void upsert({
                    principalKind: "tenant",
                    accessLevel: v as ProjectAccessRole,
                  });
                }
              }}
            >
              <option value="private">Private</option>
              <option value="view">Workspace · View</option>
              <option value="edit">Workspace · Edit</option>
              <option value="admin">Workspace · Admin</option>
            </select>
          ) : (
            <span className="pj-muted">
              {tenantGrant ? roleLabel(tenantGrant.accessLevel) : "Private"}
            </span>
          )}
        </div>

        {loading ? (
          <p className="pj-muted">Loading members…</p>
        ) : (
          memberGrants.map((g) => (
            <div key={`${g.principalKind}:${g.principalId}`} className="pw-share-row">
              <div className="pw-share-row__who">
                <span className="pw-share-avatar">
                  {g.principalKind === "org_unit" ? (
                    <Icon name="users" size={14} />
                  ) : (
                    initialFrom(g.label)
                  )}
                </span>
                <div className="pw-share-row__text">
                  <span className="pw-share-row__name">{g.label}</span>
                  <span className="pw-share-row__sub">
                    {g.isOwner
                      ? "Owner"
                      : g.principalKind === "org_unit"
                        ? "Group (Org Unit)"
                        : (g.email ?? "Workspace member")}
                  </span>
                </div>
              </div>
              {g.isOwner || !project.canManageAccess ? (
                <span className="pj-muted">{g.isOwner ? "Owner" : roleLabel(g.accessLevel)}</span>
              ) : (
                <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                  <select
                    className="pw-share-select"
                    aria-label={`Access for ${g.label}`}
                    disabled={busy}
                    value={g.accessLevel}
                    onChange={(e) =>
                      void upsert({
                        principalKind: g.principalKind === "org_unit" ? "org_unit" : "user",
                        principalId: g.principalId,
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
                  <button
                    type="button"
                    className="pw-icon-btn pw-icon-btn--danger"
                    aria-label={`Remove ${g.label}`}
                    disabled={busy}
                    onClick={() => void revoke(g.principalId)}
                  >
                    <Icon name="x" size={14} />
                  </button>
                </div>
              )}
            </div>
          ))
        )}
      </div>
    </Modal>
  );
}
