import type { InviteUserRequest, InvitedUserDto, RoleRow } from "@rantai/api-client";
import { Button, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useId, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf } from "../../../lib/resource";
import { roleName } from "../people";

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

export function inviteRequest(
  email: string,
  displayName: string,
  roleSlug: string,
): { ok: true; body: InviteUserRequest } | { ok: false; message: string } {
  const cleanEmail = email.trim().toLowerCase();
  if (!EMAIL_RE.test(cleanEmail)) return { ok: false, message: "Enter a valid email address." };
  const name = displayName.trim() || cleanEmail.split("@")[0] || cleanEmail;
  const role = roleSlug.trim();
  return {
    ok: true,
    body: { email: cleanEmail, displayName: name, ...(role ? { roleSlug: role } : {}) },
  };
}

/** Invite one person; stays open after success so the admin can invite the next. */
export function InviteModal({
  api,
  open,
  roles,
  onInvited,
  onClose,
}: {
  api: RantaiApi;
  open: boolean;
  roles: readonly RoleRow[];
  onInvited: (user: InvitedUserDto) => void;
  onClose: () => void;
}) {
  const roleId = useId();
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [role, setRole] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [invited, setInvited] = useState<InvitedUserDto | null>(null);

  const close = () => {
    setInvited(null);
    setError(null);
    onClose();
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const parsed = inviteRequest(email, name, role);
    if (!parsed.ok) {
      setError(parsed.message);
      return;
    }
    setBusy(true);
    setError(null);
    api
      .inviteAdminUser(parsed.body)
      .then((user) => {
        setInvited(user);
        setEmail("");
        setName("");
        onInvited(user);
      })
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setBusy(false));
  };

  return (
    <Modal open={open} onClose={close} title="Invite people">
      <form className="adm-form" aria-label="Invite people" onSubmit={submit}>
        <p className="adm-modal-lede">They get access as soon as they sign in.</p>
        <label className="field">
          <span className="field__label">Email</span>
          <input
            className="field__input"
            type="email"
            autoComplete="off"
            placeholder="name@company.com"
            value={email}
            onChange={(e) => setEmail(e.target.value)}
          />
        </label>
        <div className="adm-form__grid">
          <label className="field">
            <span className="field__label">Name</span>
            <input
              className="field__input"
              autoComplete="off"
              placeholder="Optional"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </label>
          <div className="field">
            <label className="field__label" htmlFor={roleId}>
              Role
            </label>
            <SelectMenu
              id={roleId}
              ariaLabel="Role"
              value={role}
              options={[
                { value: "", label: "Default role" },
                ...roles.map((r) => ({ value: r.slug, label: r.name })),
              ]}
              onChange={setRole}
            />
          </div>
        </div>
        {invited ? (
          <output className="adm-live adm-live--ok">
            Invited {invited.displayName} ({invited.email}) as {roleName(invited.roleSlug, roles)}.
          </output>
        ) : null}
        {error ? (
          <p className="adm-live adm-live--danger" role="alert">
            {error}
          </p>
        ) : null}
        <div className="adm-form__actions">
          <Button size="sm" variant="ghost" onClick={close}>
            {invited ? "Done" : "Cancel"}
          </Button>
          <Button type="submit" size="sm" variant="primary" disabled={busy || !email.trim()}>
            {busy ? "Inviting…" : "Send invite"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
