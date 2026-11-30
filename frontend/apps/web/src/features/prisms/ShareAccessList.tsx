import type { PrismGrantDto } from "@rantai/api-client";
import { Icon, cx } from "@rantai/ui";
import { type FormEvent, type RefObject, useState } from "react";
import { copyText } from "./StudioPanels";
import {
  type DirectoryPrincipal,
  type GrantPrincipalKind,
  type GrantRole,
  filterDirectory,
  initialFrom,
  isLikelyEmail,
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
    principalKind: GrantPrincipalKind;
    principalId?: string;
    email?: string;
    accessLevel: GrantRole;
  }) => Promise<PrismGrantDto | null>;
  onRevoke: (principalId: string) => Promise<void>;
}

/** Invite input (any email, workspace user, or org-unit group) and People & groups RBAC list. */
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
  const [inviteRole, setInviteRole] = useState<GrantRole>("view");
  const [inviteOpen, setInviteOpen] = useState(false);
  const [inviteRoleOpen, setInviteRoleOpen] = useState(false);
  const [openRoleId, setOpenRoleId] = useState<string | null>(null);
  const [lastInvite, setLastInvite] = useState<{ email: string; url: string } | null>(null);
  const [inviteCopied, setInviteCopied] = useState(false);

  const peopleAndGroups = grants
    .filter((g) => g.principalKind !== "tenant")
    .sort((a, b) => Number(Boolean(b.isOwner)) - Number(Boolean(a.isOwner)));
  const suggestions = filterDirectory(directory, grants, inviteQuery);
  const trimmed = inviteQuery.trim();
  const hasExactEmailMatch = suggestions.some(
    (s) => s.secondary?.toLowerCase() === trimmed.toLowerCase(),
  );
  const showDirectEmailOption = isLikelyEmail(trimmed) && !hasExactEmailMatch;

  const handleSaved = (saved: PrismGrantDto | null) => {
    if (!saved) return;
    setInviteQuery("");
    setInviteOpen(false);
    if (saved.inviteUrl) {
      setLastInvite({ email: saved.email ?? saved.label, url: saved.inviteUrl });
      setInviteCopied(false);
    }
  };

  const invitePrincipal = async (p: DirectoryPrincipal) => {
    setInviteOpen(false);
    const saved = await onGrant({
      principalKind: p.kind,
      principalId: p.id,
      accessLevel: inviteRole,
    });
    handleSaved(saved);
  };

  const inviteByEmail = async (email: string) => {
    setInviteOpen(false);
    const saved = await onGrant({
      principalKind: "user",
      email,
      accessLevel: inviteRole,
    });
    handleSaved(saved);
  };

  const submitInvite = async (e: FormEvent) => {
    e.preventDefault();
    if (!trimmed) return;
    const exact = suggestions[0];
    if (exact && !trimmed.includes("@")) {
      await invitePrincipal(exact);
      return;
    }
    await inviteByEmail(trimmed);
  };

  return (
    <>
      <form className="pz-sh-invite" onSubmit={(e) => void submitInvite(e)}>
        <div className="pz-sh-invite__row">
          <input
            ref={inviteRef}
            type="text"
            className="pz-sh-invite__input"
            placeholder="Invite by email, user, or group…"
            aria-label="Invite people or groups"
            value={inviteQuery}
            onFocus={() => {
              setInviteOpen(true);
              setInviteRoleOpen(false);
            }}
            onKeyDown={(e) => {
              if (e.key === "Escape") setInviteOpen(false);
            }}
            onChange={(e) => {
              setInviteQuery(e.target.value);
              setInviteOpen(true);
            }}
          />
          <div className="pz-sh-drop">
            <button
              type="button"
              className="pz-sh-rolebtn pz-sh-rolebtn--invite"
              aria-label="Invite permission"
              aria-haspopup="menu"
              aria-expanded={inviteRoleOpen}
              disabled={busy}
              onClick={() => {
                setInviteRoleOpen((v) => !v);
                setInviteOpen(false);
              }}
            >
              <span>{roleLabel(inviteRole)}</span>
              <Icon name="chevron-down" size={12} />
            </button>
            {inviteRoleOpen ? (
              <div className="pz-sh-menu pz-sh-menu--right" role="menu">
                {GRANT_ROLES.map((r) => (
                  <button
                    key={r.id}
                    type="button"
                    role="menuitemradio"
                    aria-checked={inviteRole === r.id}
                    className="pz-sh-menu__row"
                    onClick={() => {
                      setInviteRole(r.id);
                      setInviteRoleOpen(false);
                    }}
                  >
                    <span>{r.label}</span>
                    {inviteRole === r.id ? <Icon name="check" size={13} /> : null}
                  </button>
                ))}
              </div>
            ) : null}
          </div>
          <button
            type="submit"
            className="pz-sh-invite__btn"
            disabled={busy || !trimmed}
            aria-label="Send invite"
          >
            Invite
          </button>
        </div>

        {inviteOpen && (suggestions.length > 0 || showDirectEmailOption) ? (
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
            {showDirectEmailOption ? (
              <button
                type="button"
                role="menuitem"
                className="pz-sh-menu__row"
                onClick={() => void inviteByEmail(trimmed)}
              >
                <span className="pz-sh-avatar pz-sh-avatar--sm pz-sh-avatar--pending">
                  {initialFrom(trimmed)}
                </span>
                <span className="pz-sh-person__text">
                  <span className="pz-sh-person__name">Invite {trimmed}</span>
                  <span className="pz-sh-person__sub">Send personal invite link</span>
                </span>
                <span className="pz-sh-menu__tag">Invite</span>
              </button>
            ) : null}
          </div>
        ) : null}
      </form>

      {lastInvite ? (
        <output className="pz-sh-invited">
          <div className="pz-sh-invited__text">
            <span className="pz-sh-invited__title">Invite ready for {lastInvite.email}</span>
            <span className="pz-sh-invited__sub">
              Works immediately via personal link &amp; auto-links on sign-in.
            </span>
          </div>
          <button
            type="button"
            className="pz-sh-invited__copy"
            onClick={() => {
              void copyText(lastInvite.url).then(() => setInviteCopied(true));
            }}
          >
            {inviteCopied ? "Copied!" : "Copy invite"}
          </button>
          <button
            type="button"
            className="pz-sh__iconbtn"
            aria-label="Dismiss invite banner"
            onClick={() => setLastInvite(null)}
          >
            <Icon name="x" size={13} />
          </button>
        </output>
      ) : null}

      {peopleAndGroups.length > 0 ? (
        <div className="pz-sh-sec">
          <span className="pz-sh-sec__title">People & groups with access</span>
          <ul className="pz-sh-people">
            {peopleAndGroups.map((g) => {
              const isYou = g.principalKind === "user" && g.principalId === currentUserId;
              const isPending = g.principalKind === "email_invite" || g.status === "pending";
              const roleMenuOpen = openRoleId === g.principalId;
              const principalKind: GrantPrincipalKind =
                g.principalKind === "org_unit"
                  ? "org_unit"
                  : g.principalKind === "email_invite"
                    ? "email_invite"
                    : "user";
              return (
                <li key={`${g.principalKind}:${g.principalId}`} className="pz-sh-person">
                  <span
                    className={cx(
                      "pz-sh-avatar",
                      g.principalKind === "org_unit" && "pz-sh-avatar--group",
                      isPending && "pz-sh-avatar--pending",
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
                      {isPending ? <span className="pz-sh-pill">Pending</span> : null}
                    </span>
                    <span className="pz-sh-person__sub">
                      {g.principalKind === "org_unit"
                        ? "Group"
                        : isPending
                          ? "Email invite · pending sign-in"
                          : (g.email ?? "Workspace member")}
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
                                  principalKind,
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
                            {isPending ? "Revoke invite" : "Remove access"}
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
