import type { InviteUserRequest, InvitedUserDto } from "@rantai/api-client";
import { Badge, Button, Card } from "@rantai/ui";
import { type FormEvent, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf, useResource } from "../../../lib/resource";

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

export function InviteForm({
  api,
  onInvited,
  onClose,
}: {
  api: RantaiApi;
  onInvited: (user: InvitedUserDto) => void;
  onClose: () => void;
}) {
  const [roles] = useResource(() => api.listAdminRoles(), api);
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [role, setRole] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [invited, setInvited] = useState<InvitedUserDto | null>(null);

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
    <Card title="Invite people" description="They get access as soon as they sign in.">
      <form className="adm-inline adm-invite" aria-label="Invite people" onSubmit={submit}>
        <input
          className="field__input"
          type="email"
          aria-label="Email"
          placeholder="name@company.com"
          value={email}
          onChange={(e) => setEmail(e.target.value)}
        />
        <input
          className="field__input"
          aria-label="Name"
          placeholder="Full name"
          value={name}
          onChange={(e) => setName(e.target.value)}
        />
        <select
          className="field__input"
          aria-label="Role"
          value={role}
          onChange={(e) => setRole(e.target.value)}
        >
          <option value="">Default role</option>
          {roles.kind === "ready"
            ? roles.data.data.map((r) => (
                <option key={r.id} value={r.slug}>
                  {r.name}
                </option>
              ))
            : null}
        </select>
        <Button type="submit" size="sm" variant="primary" disabled={busy || !email.trim()}>
          {busy ? "Inviting…" : "Send invite"}
        </Button>
        <Button size="sm" variant="ghost" onClick={onClose}>
          Done
        </Button>
      </form>
      {invited ? (
        <output className="adm-live">
          Invited <b>{invited.displayName}</b> ({invited.email}) as {invited.roleSlug}{" "}
          <Badge tone={invited.status === "active" ? "success" : "neutral"}>{invited.status}</Badge>
        </output>
      ) : null}
      {error ? (
        <p className="adm-live adm-live--danger" role="alert">
          {error}
        </p>
      ) : null}
    </Card>
  );
}
