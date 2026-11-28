import type { MeProfileDto, UserSessionDto } from "@rantai/api-client";
import { Badge, Button } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { type Resource, failureCopy, failureOf, settle } from "../../../lib/resource";
import type { CurrentUser } from "../../workspace/data";
import { LiveNote, Section } from "../Row";
import {
  type ProfileDraft,
  lastActive,
  loadSessions,
  profileDraft,
  profilePatch,
  saveProfile,
  sessionDevice,
  signOutSession,
} from "../account";

export interface AccountPaneProps {
  api: RantaiApi;
  /** Shown until `/v1/me` answers, so the pane never opens blank. */
  user: CurrentUser;
  /** Preloaded data (tests); otherwise fetched on mount. */
  initialMe?: MeProfileDto;
  initialSessions?: UserSessionDto[];
}

export function AccountPane({ api, user, initialMe, initialSessions }: AccountPaneProps) {
  return (
    <>
      <ProfileSection api={api} user={user} {...(initialMe ? { initialMe } : {})} />
      <SessionsSection api={api} {...(initialSessions ? { initialSessions } : {})} />
    </>
  );
}

function ProfileSection({
  api,
  user,
  initialMe,
}: {
  api: RantaiApi;
  user: CurrentUser;
  initialMe?: MeProfileDto;
}) {
  const [me, setMe] = useState<Resource<MeProfileDto>>(
    initialMe ? { kind: "ready", data: initialMe } : { kind: "loading" },
  );
  const [draft, setDraft] = useState<ProfileDraft | null>(
    initialMe ? profileDraft(initialMe) : null,
  );
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ text: string; tone: "muted" | "danger" } | null>(null);

  useEffect(() => {
    if (initialMe) return;
    let active = true;
    void settle(() => api.getMe()).then((r) => {
      if (!active) return;
      setMe(r);
      if (r.kind === "ready") setDraft(profileDraft(r.data));
    });
    return () => {
      active = false;
    };
  }, [api, initialMe]);

  const saved = me.kind === "ready" ? profileDraft(me.data) : null;
  const dirty = saved && draft ? Object.keys(profilePatch(saved, draft)).length > 0 : false;
  const set = (patch: Partial<ProfileDraft>) => {
    setNote(null);
    setDraft((d) => (d ? { ...d, ...patch } : d));
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!saved || !draft || !dirty) return;
    setBusy(true);
    saveProfile(api, saved, draft)
      .then((next) => {
        if (next) {
          setMe({ kind: "ready", data: next });
          setDraft(profileDraft(next));
        }
        setNote({ text: "Saved", tone: "muted" });
      })
      .catch((err) => setNote({ text: failureOf(err).message, tone: "danger" }))
      .finally(() => setBusy(false));
  };

  const email = me.kind === "ready" ? me.data.email : user.email;
  const name = draft?.displayName || user.name;
  return (
    <Section title="Profile">
      <form className="s-form" aria-label="Profile" onSubmit={submit}>
        <div className="av-row">
          <span className="av-lg" aria-hidden="true">
            {name.slice(0, 1).toUpperCase()}
          </span>
          <div className="av-row__txt">
            <b>{name}</b>
            <span>
              {me.kind === "ready" ? `${me.data.tenantName} · ${me.data.roleSlug}` : email}
            </span>
          </div>
        </div>
        <div className="grid-2">
          <label className="field">
            <span className="field__label">Full name</span>
            <input
              className="field__input"
              value={draft?.displayName ?? user.name}
              disabled={!draft}
              onChange={(e) => set({ displayName: e.target.value })}
            />
          </label>
          <label className="field">
            <span className="field__label">What should RantAI call you?</span>
            <input
              className="field__input"
              value={draft?.nickname ?? ""}
              disabled={!draft}
              placeholder={user.name.split(" ")[0]}
              onChange={(e) => set({ nickname: e.target.value })}
            />
          </label>
        </div>
        <label className="field">
          <span className="field__label">What kind of work do you do?</span>
          <input
            className="field__input"
            value={draft?.workType ?? ""}
            disabled={!draft}
            placeholder="Legal, engineering, sales…"
            onChange={(e) => set({ workType: e.target.value })}
          />
        </label>
        <label className="field">
          <span className="field__label">Email</span>
          <input className="field__input" value={email} readOnly />
        </label>
        <div className="s-form__actions">
          {note ? <LiveNote tone={note.tone}>{note.text}</LiveNote> : null}
          {me.kind === "loading" ? <LiveNote>Loading your profile…</LiveNote> : null}
          {me.kind === "error" ? <LiveNote>{failureCopy(me.reason)}</LiveNote> : null}
          <Button type="submit" size="sm" variant="primary" disabled={busy || !dirty}>
            {busy ? "Saving…" : "Save"}
          </Button>
        </div>
      </form>
    </Section>
  );
}

function SessionsSection({
  api,
  initialSessions,
}: {
  api: RantaiApi;
  initialSessions?: UserSessionDto[];
}) {
  const [sessions, setSessions] = useState<Resource<UserSessionDto[]>>(
    initialSessions ? { kind: "ready", data: initialSessions } : { kind: "loading" },
  );
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialSessions) return;
    let active = true;
    void settle(() => loadSessions(api)).then((r) => {
      if (active) setSessions(r);
    });
    return () => {
      active = false;
    };
  }, [api, initialSessions]);

  const signOut = (id: string) => {
    if (sessions.kind !== "ready") return;
    setBusy(id);
    setError(null);
    signOutSession(api, sessions.data, id)
      .then((data) => setSessions({ kind: "ready", data }))
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setBusy(null));
  };

  return (
    <Section
      title="Where you're signed in"
      description="Sign out of any device you don't recognize."
    >
      {sessions.kind === "loading" ? <LiveNote>Loading sessions…</LiveNote> : null}
      {sessions.kind === "error" ? <LiveNote>{failureCopy(sessions.reason)}</LiveNote> : null}
      {sessions.kind === "ready" ? (
        <table className="s-table">
          <thead>
            <tr>
              <th>Device</th>
              <th>Signed in</th>
              <th>Last active</th>
              <th>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {sessions.data.map((s) => (
              <tr key={s.id}>
                <td>
                  <b>{sessionDevice(s)}</b>
                  {s.isCurrent ? (
                    <Badge tone="success" className="s-table__badge">
                      This device
                    </Badge>
                  ) : null}
                </td>
                <td className="rai-muted">{new Date(s.createdAt).toLocaleDateString()}</td>
                <td className="rai-muted">{lastActive(s)}</td>
                <td className="s-table__end">
                  {s.isCurrent ? null : (
                    <Button
                      size="sm"
                      variant="ghost"
                      disabled={busy !== null}
                      aria-label={`Sign out ${sessionDevice(s)}`}
                      onClick={() => signOut(s.id)}
                    >
                      {busy === s.id ? "Signing out…" : "Sign out"}
                    </Button>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      ) : null}
      {error ? <LiveNote tone="danger">{error}</LiveNote> : null}
    </Section>
  );
}
