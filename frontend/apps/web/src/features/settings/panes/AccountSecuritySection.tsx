import type {
  ApiKeyDto,
  DataExportDto,
  LinkedAccountsResponse,
  MfaEnrollResponse,
  MfaStatusDto,
} from "@rantai/api-client";
import { Badge, Button } from "@rantai/ui";
import { type FormEvent, useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf } from "../../../lib/resource";
import { LiveNote, Row, Section } from "../Row";

const AVAILABLE_SCOPES = ["chat:read", "chat:write", "kb:read", "kb:write", "agents:read"] as const;

export function AccountSecuritySection({ api }: { api: RantaiApi }) {
  const [mfa, setMfa] = useState<MfaStatusDto | null>(null);
  const [keys, setKeys] = useState<ApiKeyDto[]>([]);
  const [linked, setLinked] = useState<LinkedAccountsResponse | null>(null);
  const [exports, setExports] = useState<DataExportDto[]>([]);
  const [loaded, setLoaded] = useState(false);

  // Password form
  const [curPw, setCurPw] = useState("");
  const [newPw, setNewPw] = useState("");
  const [pwBusy, setPwBusy] = useState(false);
  const [pwNote, setPwNote] = useState<{ text: string; tone: "muted" | "danger" } | null>(null);

  // MFA enrollment
  const [enroll, setEnroll] = useState<MfaEnrollResponse | null>(null);
  const [totpCode, setTotpCode] = useState("");
  const [mfaBusy, setMfaBusy] = useState(false);
  const [mfaNote, setMfaNote] = useState<{ text: string; tone: "muted" | "danger" } | null>(null);

  // API keys
  const [keyName, setKeyName] = useState("");
  const [keyExpiry, setKeyExpiry] = useState("90");
  const [selectedScopes, setSelectedScopes] = useState<string[]>(["chat:read", "chat:write"]);
  const [createdSecret, setCreatedSecret] = useState<string | null>(null);
  const [keyBusy, setKeyBusy] = useState(false);
  const [keyNote, setKeyNote] = useState<string | null>(null);

  // Linked accounts & exports
  const [linkNote, setLinkNote] = useState<string | null>(null);
  const [exportBusy, setExportBusy] = useState(false);
  const [exportNote, setExportNote] = useState<string | null>(null);

  const loadAll = useCallback(() => {
    void Promise.allSettled([
      api.getMfaStatus(),
      api.listApiKeys(),
      api.listLinkedAccounts(),
      api.listDataExports(),
    ]).then(([mRes, kRes, lRes, eRes]) => {
      if (mRes.status === "fulfilled") setMfa(mRes.value);
      if (kRes.status === "fulfilled") setKeys(kRes.value.data);
      if (lRes.status === "fulfilled") setLinked(lRes.value);
      if (eRes.status === "fulfilled") setExports(eRes.value.data);
      setLoaded(true);
    });
  }, [api]);

  useEffect(() => {
    loadAll();
  }, [loadAll]);

  const submitPassword = (event: FormEvent) => {
    event.preventDefault();
    if (!curPw || newPw.length < 10) {
      setPwNote({ text: "Enter current password and a new password (10+ chars).", tone: "danger" });
      return;
    }
    setPwBusy(true);
    setPwNote(null);
    api
      .changePassword({ currentPassword: curPw, newPassword: newPw })
      .then((res) => {
        setCurPw("");
        setNewPw("");
        setPwNote({
          text:
            res.revokedOtherSessions > 0
              ? `Password updated · signed out ${res.revokedOtherSessions} other device(s).`
              : "Password updated.",
          tone: "muted",
        });
      })
      .catch((err) => setPwNote({ text: failureOf(err).message, tone: "danger" }))
      .finally(() => setPwBusy(false));
  };

  const startMfa = () => {
    setMfaBusy(true);
    setMfaNote(null);
    api
      .enrollTotpMfa()
      .then((res) => setEnroll(res))
      .catch((err) => setMfaNote({ text: failureOf(err).message, tone: "danger" }))
      .finally(() => setMfaBusy(false));
  };

  const verifyMfa = (event: FormEvent) => {
    event.preventDefault();
    if (!totpCode.trim()) return;
    setMfaBusy(true);
    setMfaNote(null);
    api
      .verifyTotpMfa({ code: totpCode.trim() })
      .then(() => {
        setEnroll(null);
        setTotpCode("");
        setMfaNote({ text: "Two-factor authentication enabled.", tone: "muted" });
        loadAll();
      })
      .catch((err) => setMfaNote({ text: failureOf(err).message, tone: "danger" }))
      .finally(() => setMfaBusy(false));
  };

  const disableMfa = () => {
    setMfaBusy(true);
    setMfaNote(null);
    api
      .disableMfa()
      .then(() => {
        setMfaNote({ text: "Two-factor authentication disabled.", tone: "muted" });
        loadAll();
      })
      .catch((err) => setMfaNote({ text: failureOf(err).message, tone: "danger" }))
      .finally(() => setMfaBusy(false));
  };

  const createKey = (event: FormEvent) => {
    event.preventDefault();
    const trimmed = keyName.trim();
    if (!trimmed) return;
    setKeyBusy(true);
    setKeyNote(null);
    setCreatedSecret(null);
    const expiresInDays = Number.parseInt(keyExpiry, 10);
    api
      .createApiKey({
        name: trimmed,
        scopes: selectedScopes,
        ...(Number.isFinite(expiresInDays) && expiresInDays > 0 ? { expiresInDays } : {}),
      })
      .then((res) => {
        setCreatedSecret(res.secret);
        setKeyName("");
        setKeys((cur) => [res.key, ...cur]);
      })
      .catch((err) => setKeyNote(failureOf(err).message))
      .finally(() => setKeyBusy(false));
  };

  const revokeKey = (id: string) => {
    setKeyBusy(true);
    setKeyNote(null);
    api
      .revokeApiKey(id)
      .then(() =>
        setKeys((cur) =>
          cur.map((k) => (k.id === id ? { ...k, revokedAt: new Date().toISOString() } : k)),
        ),
      )
      .catch((err) => setKeyNote(failureOf(err).message))
      .finally(() => setKeyBusy(false));
  };

  const unlinkProvider = (provider: string) => {
    setLinkNote(null);
    api
      .unlinkSocialAccount(provider)
      .then(() => {
        setLinked((cur) =>
          cur ? { ...cur, social: cur.social.filter((s) => s.provider !== provider) } : cur,
        );
      })
      .catch((err) => setLinkNote(failureOf(err).message));
  };

  const createExport = () => {
    setExportBusy(true);
    setExportNote(null);
    api
      .createDataExport()
      .then((item) => {
        setExports((cur) => [item, ...cur]);
        setExportNote("Export ready to download (valid for 24 hours).");
      })
      .catch((err) => setExportNote(failureOf(err).message))
      .finally(() => setExportBusy(false));
  };

  if (!loaded) return null;

  return (
    <>
      {linked?.hasPassword !== false ? (
        <Section
          title="Password"
          description="Changing your password signs out every other device."
        >
          <form className="s-form" onSubmit={submitPassword}>
            <div className="grid-2">
              <label className="field">
                <span className="field__label">Current password</span>
                <input
                  type="password"
                  autoComplete="current-password"
                  className="field__input"
                  value={curPw}
                  onChange={(e) => setCurPw(e.target.value)}
                />
              </label>
              <label className="field">
                <span className="field__label">New password (min 10 chars)</span>
                <input
                  type="password"
                  autoComplete="new-password"
                  className="field__input"
                  value={newPw}
                  onChange={(e) => setNewPw(e.target.value)}
                />
              </label>
            </div>
            <div className="s-form__actions">
              {pwNote ? <LiveNote tone={pwNote.tone}>{pwNote.text}</LiveNote> : null}
              <Button type="submit" size="sm" variant="secondary" disabled={pwBusy}>
                {pwBusy ? "Updating…" : "Update password"}
              </Button>
            </div>
          </form>
        </Section>
      ) : null}

      <Section
        title="Two-factor authentication"
        description="Protect your account with a TOTP authenticator app and one-time recovery codes."
      >
        <Row
          label="Authenticator app (TOTP)"
          description={
            mfa?.enabled
              ? `Enabled · ${mfa.recoveryCodesRemaining} recovery codes left`
              : "Not enabled yet"
          }
        >
          {mfa?.enabled ? (
            <Button size="sm" variant="danger" disabled={mfaBusy} onClick={disableMfa}>
              Disable 2FA
            </Button>
          ) : (
            <Button size="sm" variant="secondary" disabled={mfaBusy} onClick={startMfa}>
              {mfaBusy ? "Starting…" : "Set up 2FA"}
            </Button>
          )}
        </Row>
        {enroll ? (
          <form className="s-confirm" onSubmit={verifyMfa}>
            <div className="s-confirm__copy">
              <b>Scan or enter secret key</b>
              <code className="rai-mono">{enroll.secretBase32}</code>
              <span className="rai-muted">
                Recovery codes (save now): {enroll.recoveryCodes.join(" · ")}
              </span>
              <input
                className="field__input"
                placeholder="Enter 6-digit code"
                value={totpCode}
                onChange={(e) => setTotpCode(e.target.value)}
              />
            </div>
            <div className="s-confirm__acts">
              <Button size="sm" variant="ghost" onClick={() => setEnroll(null)}>
                Cancel
              </Button>
              <Button type="submit" size="sm" variant="primary" disabled={mfaBusy}>
                Verify &amp; enable
              </Button>
            </div>
          </form>
        ) : null}
        {mfaNote ? <LiveNote tone={mfaNote.tone}>{mfaNote.text}</LiveNote> : null}
      </Section>

      <Section
        title="Personal API keys"
        description="Scoped, expiring tokens for scripts and CLI automation. Secrets are shown once."
      >
        <form className="s-form" onSubmit={createKey}>
          <div className="grid-2">
            <label className="field">
              <span className="field__label">Key label</span>
              <input
                className="field__input"
                placeholder="CI pipeline or local script"
                value={keyName}
                onChange={(e) => setKeyName(e.target.value)}
              />
            </label>
            <label className="field">
              <span className="field__label">Expires in (days)</span>
              <input
                type="number"
                min={1}
                max={365}
                className="field__input"
                value={keyExpiry}
                onChange={(e) => setKeyExpiry(e.target.value)}
              />
            </label>
          </div>
          <div className="s-form__actions">
            {AVAILABLE_SCOPES.map((sc) => {
              const on = selectedScopes.includes(sc);
              return (
                <button
                  key={sc}
                  type="button"
                  className={
                    on
                      ? "rai-btn rai-btn--secondary rai-btn--sm"
                      : "rai-btn rai-btn--ghost rai-btn--sm"
                  }
                  aria-pressed={on}
                  onClick={() =>
                    setSelectedScopes((cur) =>
                      cur.includes(sc) ? cur.filter((x) => x !== sc) : [...cur, sc],
                    )
                  }
                >
                  {sc}
                </button>
              );
            })}
            <Button type="submit" size="sm" variant="primary" disabled={keyBusy || !keyName.trim()}>
              {keyBusy ? "Creating…" : "Create key"}
            </Button>
          </div>
        </form>
        {createdSecret ? (
          <div className="s-confirm">
            <div className="s-confirm__copy">
              <b>Copy your new API key now — it will not be shown again</b>
              <code className="rai-mono">{createdSecret}</code>
            </div>
          </div>
        ) : null}
        {keyNote ? <LiveNote tone="danger">{keyNote}</LiveNote> : null}
        {keys.length > 0 ? (
          <table className="s-table">
            <thead>
              <tr>
                <th>Name</th>
                <th>Prefix</th>
                <th>Status</th>
                <th>
                  <span className="sr-only">Action</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {keys.map((k) => (
                <tr key={k.id}>
                  <td>{k.name}</td>
                  <td className="rai-mono">{k.keyPrefix}…</td>
                  <td>
                    <Badge tone={k.revokedAt ? "neutral" : "success"}>
                      {k.revokedAt ? "Revoked" : "Active"}
                    </Badge>
                  </td>
                  <td className="s-table__end">
                    {k.revokedAt ? null : (
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={keyBusy}
                        onClick={() => revokeKey(k.id)}
                      >
                        Revoke
                      </Button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
      </Section>

      {linked && linked.social.length > 0 ? (
        <Section
          title="Linked sign-in accounts"
          description="Social providers linked to your RantAI account."
        >
          {linked.social.map((acc) => (
            <Row
              key={acc.provider}
              label={acc.provider[0]?.toUpperCase() + acc.provider.slice(1)}
              description={acc.verifiedEmail ?? "Verified social identity"}
            >
              <Button size="sm" variant="ghost" onClick={() => unlinkProvider(acc.provider)}>
                Unlink
              </Button>
            </Row>
          ))}
          {linkNote ? <LiveNote tone="danger">{linkNote}</LiveNote> : null}
        </Section>
      ) : null}

      <Section
        title="Personal data export"
        description="Download a JSON snapshot of your profile, memories, chats, and consent history."
      >
        <div className="s-form__actions">
          <Button size="sm" variant="secondary" disabled={exportBusy} onClick={createExport}>
            {exportBusy ? "Preparing export…" : "Generate export"}
          </Button>
          {exportNote ? <LiveNote>{exportNote}</LiveNote> : null}
        </div>
        {exports.length > 0 ? (
          <table className="s-table">
            <thead>
              <tr>
                <th>Created</th>
                <th>Status</th>
                <th>
                  <span className="sr-only">Download</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {exports.map((ex) => (
                <tr key={ex.id}>
                  <td className="rai-muted">{new Date(ex.createdAt).toLocaleString()}</td>
                  <td>
                    <Badge tone={ex.status === "ready" ? "success" : "neutral"}>{ex.status}</Badge>
                  </td>
                  <td className="s-table__end">
                    {ex.status === "ready" ? (
                      <a
                        className="rai-btn rai-btn--ghost rai-btn--sm"
                        href={api.dataExportDownloadUrl(ex.id)}
                        download
                      >
                        Download JSON
                      </a>
                    ) : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : null}
      </Section>
    </>
  );
}
