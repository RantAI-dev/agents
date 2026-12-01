import { Button, Icon, SelectMenu } from "@rantai/ui";
import {
  type FormEvent,
  type KeyboardEvent,
  useCallback,
  useEffect,
  useId,
  useMemo,
  useState,
} from "react";
import {
  type ProjectAccessRole,
  initialFrom,
  roleLabel,
} from "../features/projects/projectHelpers";
import { failureOf } from "../lib/resource";
import "./resourceShare.css";

export interface SharedGrantItem {
  principalKind: string;
  principalId: string;
  accessLevel: string;
  label: string;
  email?: string | null | undefined;
  isOwner: boolean;
}

export interface ShareDirectoryEntry {
  kind: string;
  id: string;
  label: string;
  secondary?: string | null | undefined;
}

export interface UpsertShareGrantInput {
  principalKind: "user" | "org_unit" | "tenant";
  principalId?: string;
  email?: string;
  accessLevel: ProjectAccessRole;
}

export interface ResourceSharePanelProps {
  description: string;
  canManageAccess: boolean;
  loadGrants: () => Promise<{ tenantId: string; data: SharedGrantItem[] }>;
  loadDirectory: () => Promise<{ data: ShareDirectoryEntry[] }>;
  upsertGrant: (body: UpsertShareGrantInput) => Promise<unknown>;
  deleteGrant: (principalId: string) => Promise<unknown>;
  onChanged?: () => void;
}

const ROLE_OPTIONS: ReadonlyArray<{ value: ProjectAccessRole; label: string }> = [
  { value: "view", label: roleLabel("view") },
  { value: "edit", label: roleLabel("edit") },
  { value: "admin", label: roleLabel("admin") },
];

const WORKSPACE_OPTIONS = [
  { value: "none", label: "No access" },
  { value: "view", label: "Can view" },
  { value: "edit", label: "Can edit" },
] as const;

/** Shared RBAC sharing panel with SelectMenu, combobox keyboard navigation, and confirmed revoke. */
export function ResourceSharePanel({
  description,
  canManageAccess,
  loadGrants,
  loadDirectory,
  upsertGrant,
  deleteGrant,
  onChanged,
}: ResourceSharePanelProps) {
  const listId = useId();
  const [grants, setGrants] = useState<SharedGrantItem[]>([]);
  const [tenantId, setTenantId] = useState<string | null>(null);
  const [directory, setDirectory] = useState<ShareDirectoryEntry[]>([]);
  const [query, setQuery] = useState("");
  const [highlight, setHighlight] = useState(-1);
  const [inviteRole, setInviteRole] = useState<ProjectAccessRole>("view");
  const [confirmRemoveId, setConfirmRemoveId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(
    async (showLoading = false) => {
      if (showLoading) setLoading(true);
      try {
        const [gRes, dRes] = await Promise.all([loadGrants(), loadDirectory()]);
        setGrants(gRes.data);
        setTenantId(gRes.tenantId);
        setDirectory(dRes.data);
        setError(null);
      } catch (err) {
        setError(failureOf(err).message);
      } finally {
        setLoading(false);
      }
    },
    [loadDirectory, loadGrants],
  );

  useEffect(() => {
    void load(true);
  }, [load]);

  const tenantGrant = useMemo(
    () => grants.find((g) => g.principalKind === "tenant") ?? null,
    [grants],
  );
  const memberGrants = useMemo(
    () =>
      grants
        .filter((g) => g.principalKind !== "tenant")
        .sort((a, b) => Number(b.isOwner) - Number(a.isOwner)),
    [grants],
  );
  const suggestions = useMemo(() => {
    const existing = new Set(memberGrants.map((g) => `${g.principalKind}:${g.principalId}`));
    const needle = query.trim().toLowerCase();
    if (!needle) return [];
    return directory
      .filter((e) => !existing.has(`${e.kind}:${e.id}`))
      .filter((e) => `${e.label} ${e.secondary ?? ""}`.toLowerCase().includes(needle))
      .slice(0, 6);
  }, [directory, memberGrants, query]);

  const upsert = async (body: UpsertShareGrantInput) => {
    setBusy(true);
    setError(null);
    try {
      await upsertGrant(body);
      setQuery("");
      setHighlight(-1);
      await load();
      onChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const revoke = async (principalId: string) => {
    setBusy(true);
    setError(null);
    try {
      await deleteGrant(principalId);
      setConfirmRemoveId(null);
      await load();
      onChanged?.();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const submitInvite = async (e: FormEvent) => {
    e.preventDefault();
    const trimmed = query.trim();
    if (!trimmed) return;
    const picked = highlight >= 0 ? suggestions[highlight] : undefined;
    if (picked) {
      await upsert({
        principalKind: picked.kind === "org_unit" ? "org_unit" : "user",
        principalId: picked.id,
        accessLevel: inviteRole,
      });
      return;
    }
    if (!trimmed.includes("@")) {
      setError("Select a matching teammate/group from the list or enter a full email address.");
      return;
    }
    await upsert({ principalKind: "user", email: trimmed, accessLevel: inviteRole });
  };

  const onInputKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (suggestions.length === 0) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setHighlight((h) => (h + 1) % suggestions.length);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setHighlight((h) => (h <= 0 ? suggestions.length - 1 : h - 1));
    } else if (e.key === "Escape") {
      setHighlight(-1);
      setQuery("");
    }
  };

  return (
    <div className="rshare">
      <p className="rshare__desc">{description}</p>

      {canManageAccess ? (
        <form className="rshare__form" onSubmit={(e) => void submitInvite(e)}>
          <div className="rshare__bar">
            <input
              type="text"
              name="invitePrincipal"
              autoComplete="off"
              role="combobox"
              aria-expanded={suggestions.length > 0}
              aria-controls={listId}
              aria-autocomplete="list"
              aria-label="Invite user or group"
              className="cmodal__input rshare__input"
              value={query}
              onChange={(e) => {
                setQuery(e.target.value);
                setHighlight(-1);
              }}
              onKeyDown={onInputKeyDown}
              placeholder="Invite by email or search a group…"
            />
            <div className="rshare__role">
              <SelectMenu
                ariaLabel="Invite access level"
                value={inviteRole}
                options={ROLE_OPTIONS}
                onChange={setInviteRole}
              />
            </div>
            <Button type="submit" size="sm" variant="primary" disabled={busy || !query.trim()}>
              Share
            </Button>
          </div>
          {suggestions.length > 0 ? (
            <ul id={listId} className="rshare__suggest" aria-label="Matching people and groups">
              {suggestions.map((entry, idx) => (
                <li key={`${entry.kind}:${entry.id}`}>
                  <button
                    type="button"
                    className={`rshare__suggest-btn${highlight === idx ? " is-active" : ""}`}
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
                      <span className="rshare__suggest-sub">{entry.secondary}</span>
                    ) : null}
                  </button>
                </li>
              ))}
            </ul>
          ) : null}
        </form>
      ) : null}

      {error ? (
        <p className="rshare__err" role="alert">
          {error}
        </p>
      ) : null}

      {loading ? (
        <div className="rshare__list" aria-busy="true" aria-label="Loading access">
          <div className="rshare__skel" />
        </div>
      ) : (
        <div className="rshare__list">
          {memberGrants.map((grant) => {
            const level: ProjectAccessRole =
              grant.accessLevel === "admin" || grant.accessLevel === "edit"
                ? grant.accessLevel
                : "view";
            const confirming = confirmRemoveId === grant.principalId;
            return (
              <div key={`${grant.principalKind}:${grant.principalId}`} className="rshare__row">
                <span className="rshare__avatar" aria-hidden="true">
                  {grant.principalKind === "org_unit" ? (
                    <Icon name="users" size={14} />
                  ) : (
                    initialFrom(grant.label)
                  )}
                </span>
                <div className="rshare__info">
                  <span className="rshare__name">{grant.label}</span>
                  {grant.email ? <span className="rshare__sub">{grant.email}</span> : null}
                </div>
                {grant.isOwner || !canManageAccess ? (
                  <span className="rshare__badge">
                    {grant.isOwner ? "Owner" : roleLabel(grant.accessLevel)}
                  </span>
                ) : (
                  <div className="rshare__acts">
                    <SelectMenu
                      ariaLabel={`Access for ${grant.label}`}
                      value={level}
                      options={ROLE_OPTIONS}
                      disabled={busy}
                      onChange={(accessLevel) =>
                        void upsert({
                          principalKind: grant.principalKind === "org_unit" ? "org_unit" : "user",
                          principalId: grant.principalId,
                          accessLevel,
                        })
                      }
                    />
                    {confirming ? (
                      <>
                        <Button
                          size="sm"
                          variant="danger"
                          disabled={busy}
                          onClick={() => void revoke(grant.principalId)}
                        >
                          Remove
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          onClick={() => setConfirmRemoveId(null)}
                        >
                          Cancel
                        </Button>
                      </>
                    ) : (
                      <Button
                        size="sm"
                        variant="ghost"
                        iconOnly
                        disabled={busy}
                        aria-label={`Remove ${grant.label}`}
                        icon={<Icon name="x" size={14} />}
                        onClick={() => setConfirmRemoveId(grant.principalId)}
                      />
                    )}
                  </div>
                )}
              </div>
            );
          })}

          {canManageAccess && tenantId ? (
            <div className="rshare__row rshare__row--ws">
              <span className="rshare__avatar" aria-hidden="true">
                <Icon name="globe" size={14} />
              </span>
              <div className="rshare__info">
                <span className="rshare__name">Everyone in workspace</span>
                <span className="rshare__sub">
                  {tenantGrant
                    ? `All members have “${roleLabel(tenantGrant.accessLevel)}” access`
                    : "Only invited people and groups can access"}
                </span>
              </div>
              <div className="rshare__acts">
                <SelectMenu
                  ariaLabel="Workspace-wide access"
                  value={
                    tenantGrant?.accessLevel === "edit"
                      ? "edit"
                      : tenantGrant?.accessLevel === "view"
                        ? "view"
                        : "none"
                  }
                  options={WORKSPACE_OPTIONS}
                  disabled={busy}
                  onChange={(val) => {
                    if (val === "none") {
                      if (tenantGrant) void revoke(tenantGrant.principalId);
                    } else {
                      void upsert({
                        principalKind: "tenant",
                        principalId: tenantId,
                        accessLevel: val,
                      });
                    }
                  }}
                />
              </div>
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}
