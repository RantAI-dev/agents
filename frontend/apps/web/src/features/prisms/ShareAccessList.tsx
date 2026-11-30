import type { PrismGrantDto } from "@rantai/api-client";
import { Icon, cx } from "@rantai/ui";
import { type FormEvent, type RefObject, useState } from "react";
import {
  type DirectoryPrincipal,
  type GrantRole,
  filterDirectory,
  initialFrom,
  roleLabel,
} from "./prismAccess";

const GRANT_ROLES: readonly { id: GrantRole; label: string }[] = [
  { id: "view", label: "Can view" },
  { id: "edit", label: "Can edit" },
  { id: "admin", label: "Admin" },
];

export interface ShareAccessListProps {
  grants: readonly PrismGrantDto[];
  directory: readonly DirectoryPrincipal[];
  currentUserId: string | null;
  busy: boolean;
  inviteRef: RefObject<HTMLInputElement | null>;
  onGrant: (body: {
    principalKind: "user" | "org_unit" | "tenant";
    principalId?: string;
    email?: string;
    accessLevel: GrantRole;
  }) => Promise<boolean>;
  onRevoke: (principalId: string) => Promise<void>;
}

/** Invite input (people by email + org-unit groups autocomplete) and People & groups RBAC list. */
export function ShareAccessList({
  grants,
  directory,
  currentUserId,
  busy,
  inviteRef,
  onGrant,
  onRevoke,
}: ShareAccessListProps) {
  const [inviteQuery, setInviteQuery] = useState("");
  const [inviteOpen, setInviteOpen] = useState(false);
  const [openRoleId, setOpenRoleId] = useState<string | null>(null);

  const peopleAndGroups = grants
    .filter((g) => g.principalKind !== "tenant")
    .sort((a, b) => Number(Boolean(b.isOwner)) - Number(Boolean(a.isOwner)));
  const suggestions = filterDirectory(directory, grants, inviteQuery);

  const invitePrincipal = async (p: DirectoryPrincipal) => {
    setInviteQuery("");
    setInviteOpen(false);
    await onGrant({ principalKind: p.kind, principalId: p.id, accessLevel: "view" });
  };

  const submitInvite = async (e: FormEvent) => {
    e.preventDefault();
    const q = inviteQuery.trim();
    if (!q) return;
    const exact = suggestions[0];
    if (exact && !q.includes("@")) {
      await invitePrincipal(exact);
      return;
    }
    setInviteOpen(false);
    const ok = await onGrant({ principalKind: "user", email: q, accessLevel: "view" });
    if (ok) setInviteQuery("");
  };

  return (
    <>
      <form className="pz-sh-invite" onSubmit={(e) => void submitInvite(e)}>
        <input
          ref={inviteRef}
          type="text"
          className="pz-sh-invite__input"
          placeholder="Invite people by email or add a group…"
          aria-label="Invite people or groups"
          value={inviteQuery}
          onFocus={() => setInviteOpen(true)}
          onChange={(e) => {
            setInviteQuery(e.target.value);
            setInviteOpen(true);
          }}
        />
        {inviteOpen && suggestions.length > 0 ? (
          <div className="pz-sh-menu pz-sh-menu--full" role="menu" aria-label="People and groups">
            {suggestions.map((p) => (
              <button
                key={`${p.kind}:${p.id}`}
                type="button"
                role="menuitem"
                className="pz-sh-menu__row"
                onClick={() => void invitePrincipal(p)}
              >
                <span
                  className={cx(
                    "pz-sh-avatar pz-sh-avatar--sm",
                    p.kind === "org_unit" && "pz-sh-avatar--group",
                  )}
                >
                  {p.kind === "org_unit" ? <Icon name="users" size={12} /> : initialFrom(p.label)}
                </span>
                <span className="pz-sh-person__text">
                  <span className="pz-sh-person__name">{p.label}</span>
                  {p.secondary ? <span className="pz-sh-person__sub">{p.secondary}</span> : null}
                </span>
                <span className="pz-sh-menu__tag">Add</span>
              </button>
            ))}
          </div>
        ) : null}
      </form>

      {peopleAndGroups.length > 0 ? (
        <div className="pz-sh-sec">
          <span className="pz-sh-sec__title">People & groups with access</span>
          <ul className="pz-sh-people">
            {peopleAndGroups.map((g) => {
              const isYou = g.principalKind === "user" && g.principalId === currentUserId;
              const roleMenuOpen = openRoleId === g.principalId;
              return (
                <li key={`${g.principalKind}:${g.principalId}`} className="pz-sh-person">
                  <span
                    className={cx(
                      "pz-sh-avatar",
                      g.principalKind === "org_unit" && "pz-sh-avatar--group",
                    )}
                    aria-hidden="true"
                  >
                    {g.principalKind === "org_unit" ? (
                      <Icon name="users" size={14} />
                    ) : (
                      initialFrom(g.label)
                    )}
                  </span>
                  <div className="pz-sh-person__text">
                    <span className="pz-sh-person__name">
                      {g.label}
                      {isYou ? <span className="pz-sh-you"> (you)</span> : null}
                    </span>
                    <span className="pz-sh-person__sub">
                      {g.principalKind === "org_unit" ? "Group" : (g.email ?? "Workspace member")}
                    </span>
                  </div>
                  {g.isOwner ? (
                    <span className="pz-sh-owner">Owner</span>
                  ) : (
                    <div className="pz-sh-drop">
                      <button
                        type="button"
                        className="pz-sh-rolebtn"
                        aria-haspopup="menu"
                        aria-expanded={roleMenuOpen}
                        disabled={busy}
                        onClick={() => setOpenRoleId(roleMenuOpen ? null : g.principalId)}
                      >
                        <span>{roleLabel(g.accessLevel)}</span>
                        <Icon name="chevron-down" size={12} />
                      </button>
                      {roleMenuOpen ? (
                        <div className="pz-sh-menu pz-sh-menu--right" role="menu">
                          {GRANT_ROLES.map((r) => (
                            <button
                              key={r.id}
                              type="button"
                              role="menuitemradio"
                              aria-checked={g.accessLevel === r.id}
                              className="pz-sh-menu__row"
                              onClick={() => {
                                setOpenRoleId(null);
                                void onGrant({
                                  principalKind:
                                    g.principalKind === "org_unit" ? "org_unit" : "user",
                                  principalId: g.principalId,
                                  accessLevel: r.id,
                                });
                              }}
                            >
                              <span>{r.label}</span>
                              {g.accessLevel === r.id ? <Icon name="check" size={13} /> : null}
                            </button>
                          ))}
                          <hr className="pz-sh-menu__sep" />
                          <button
                            type="button"
                            role="menuitem"
                            className="pz-sh-menu__row pz-sh-menu__row--danger"
                            onClick={() => {
                              setOpenRoleId(null);
                              void onRevoke(g.principalId);
                            }}
                          >
                            Remove access
                          </button>
                        </div>
                      ) : null}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
      ) : null}
    </>
  );
}
