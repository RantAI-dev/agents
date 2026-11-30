import type { CreateIdentityProviderRequest, IdentityProviderDto } from "@rantai/api-client";
import { Badge, Button, Card, Icon } from "@rantai/ui";
import { type FormEvent, useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { type Resource, failureOf, settle } from "../../../lib/resource";
import { LiveState } from "./LiveState";
import { PageHead } from "./PageHead";

export const SSO_KINDS = [{ value: "oidc", label: "OpenID Connect" }] as const;

const DOMAIN_RE = /^(?=.{1,253}$)([a-z0-9-]+\.)+[a-z]{2,}$/;

export interface SsoDraft {
  kind: string;
  displayName: string;
  issuerUrl: string;
  clientId: string;
  domain: string;
}

export function ssoRequest(
  d: SsoDraft,
): { ok: true; body: CreateIdentityProviderRequest } | { ok: false; message: string } {
  const displayName = d.displayName.trim();
  const issuerUrl = d.issuerUrl.trim();
  const clientId = d.clientId.trim();
  const domain = d.domain.trim().toLowerCase();
  if (!displayName) return { ok: false, message: "Name the provider." };
  if (!/^https:\/\//.test(issuerUrl)) return { ok: false, message: "Issuer URL must use https." };
  if (!clientId) return { ok: false, message: "Enter the client ID." };
  if (domain && !DOMAIN_RE.test(domain))
    return { ok: false, message: "Enter a domain like acme.co." };
  return {
    ok: true,
    body: {
      kind: d.kind,
      displayName,
      issuerUrl,
      clientId,
      ...(domain ? { pendingDomain: domain } : {}),
    },
  };
}

const EMPTY: SsoDraft = { kind: "oidc", displayName: "", issuerUrl: "", clientId: "", domain: "" };

export function SsoSection({
  api,
  initialProviders,
}: {
  api: RantaiApi;
  initialProviders?: IdentityProviderDto[];
}) {
  const [providers, setProviders] = useState<Resource<IdentityProviderDto[]>>(
    initialProviders ? { kind: "ready", data: initialProviders } : { kind: "loading" },
  );
  const [adding, setAdding] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const replaceProvider = (updated: IdentityProviderDto) => {
    setProviders((cur) =>
      cur.kind === "ready"
        ? { kind: "ready", data: cur.data.map((item) => (item.id === updated.id ? updated : item)) }
        : cur,
    );
  };

  const toggleEnabled = (provider: IdentityProviderDto) => {
    setBusyId(provider.id);
    setActionError(null);
    api
      .updateAdminSso(provider.id, { isEnabled: !provider.isEnabled })
      .then(replaceProvider)
      .catch((err) => setActionError(failureOf(err).message))
      .finally(() => setBusyId(null));
  };

  useEffect(() => {
    if (initialProviders) return;
    let active = true;
    void settle(async () => (await api.listAdminSso()).data).then((r) => {
      if (active) setProviders(r);
    });
    return () => {
      active = false;
    };
  }, [api, initialProviders]);

  const list = providers.kind === "ready" ? providers.data : [];
  const pending = list.filter((p) => p.pendingDomain && p.dnsTxtToken);

  return (
    <>
      <PageHead
        title="SSO & Security"
        description="Let people sign in with your company account and keep sign-in rules in one place."
        actions={
          adding ? undefined : (
            <Button
              variant="primary"
              size="sm"
              icon={<Icon name="plus" size={15} />}
              onClick={() => setAdding(true)}
            >
              Add provider
            </Button>
          )
        }
      />
      {adding ? (
        <AddProviderForm
          api={api}
          onClose={() => setAdding(false)}
          onCreated={(p) => {
            setProviders({ kind: "ready", data: [p, ...list.filter((x) => x.id !== p.id)] });
            setAdding(false);
          }}
        />
      ) : null}
      {pending.map((p) => (
        <DomainCard key={p.id} api={api} provider={p} onVerified={replaceProvider} />
      ))}
      <Card title="Sign-in providers">
        {actionError ? (
          <p className="adm-live adm-live--danger" role="alert">
            {actionError}
          </p>
        ) : null}
        {providers.kind !== "ready" ? (
          <LiveState resource={providers} icon="key" what="sign-in providers" />
        ) : list.length === 0 ? (
          <p className="adm-live">No providers yet. People sign in with email and password.</p>
        ) : (
          <table className="adm-tbl">
            <thead>
              <tr>
                <th>Provider</th>
                <th>Protocol</th>
                <th>Domains</th>
                <th>Status</th>
                <th>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {list.map((p) => (
                <tr key={p.id}>
                  <td>
                    <b>{p.displayName}</b> <span className="rai-muted rai-mono">{p.clientId}</span>
                  </td>
                  <td>{SSO_KINDS.find((k) => k.value === p.kind)?.label ?? p.kind}</td>
                  <td className="rai-mono">
                    {[
                      ...p.verifiedDomains,
                      ...(p.pendingDomain ? [`${p.pendingDomain} (pending)`] : []),
                    ].join(", ") || "—"}
                  </td>
                  <td>
                    <Badge tone={p.isEnabled ? "success" : "neutral"} dot>
                      {p.isEnabled ? "Active" : "Off"}
                    </Badge>
                  </td>
                  <td>
                    <Button
                      size="sm"
                      variant={p.isEnabled ? "ghost" : "secondary"}
                      disabled={busyId === p.id || (!p.isEnabled && p.verifiedDomains.length === 0)}
                      onClick={() => toggleEnabled(p)}
                    >
                      {busyId === p.id ? "Updating…" : p.isEnabled ? "Turn off" : "Enable"}
                    </Button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </Card>
    </>
  );
}

function DomainCard({
  api,
  provider,
  onVerified,
}: {
  api: RantaiApi;
  provider: IdentityProviderDto;
  onVerified: (updated: IdentityProviderDto) => void;
}) {
  const [copied, setCopied] = useState<"ok" | "failed" | null>(null);
  const [verifying, setVerifying] = useState(false);
  const [verifyError, setVerifyError] = useState<string | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  const domain = provider.pendingDomain ?? "";
  const token = provider.dnsTxtToken ?? "";
  const verify = () => {
    setVerifying(true);
    setVerifyError(null);
    api
      .verifyAdminSsoDomain(provider.id)
      .then(onVerified)
      .catch((err) => setVerifyError(failureOf(err).message))
      .finally(() => setVerifying(false));
  };
  const copy = () => {
    const done = (r: "ok" | "failed") => {
      setCopied(r);
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(() => setCopied(null), 1800);
    };
    if (!navigator.clipboard) return done("failed");
    navigator.clipboard.writeText(token).then(
      () => done("ok"),
      () => done("failed"),
    );
  };
  return (
    <Card
      title="Company domain"
      description={`Add this record at your DNS provider to prove you own ${domain} for ${provider.displayName}.`}
      actions={
        <div className="adm-form__actions">
          <Badge tone="warning" dot>
            Waiting for record
          </Badge>
          <Button size="sm" variant="primary" disabled={verifying} onClick={verify}>
            {verifying ? "Checking DNS…" : "Verify domain"}
          </Button>
        </div>
      }
    >
      {verifyError ? (
        <p className="adm-live adm-live--danger" role="alert">
          {verifyError}
        </p>
      ) : null}
      <dl className="dns">
        <div>
          <dt>Domain</dt>
          <dd className="rai-mono">{domain}</dd>
        </div>
        <div>
          <dt>Type</dt>
          <dd className="rai-mono">TXT</dd>
        </div>
        <div>
          <dt>Name</dt>
          {/* The server issues the token but names no subdomain, so the record sits at the root. */}
          <dd className="rai-mono">{domain} (root, @)</dd>
        </div>
        <div>
          <dt>Value</dt>
          <dd className="dns__value">
            <code className="rai-mono">{token}</code>
            <Button size="sm" variant="ghost" icon={<Icon name="copy" size={14} />} onClick={copy}>
              {copied === "ok" ? "Copied" : copied === "failed" ? "Copy failed" : "Copy"}
            </Button>
          </dd>
        </div>
      </dl>
    </Card>
  );
}

function AddProviderForm({
  api,
  onCreated,
  onClose,
}: {
  api: RantaiApi;
  onCreated: (p: IdentityProviderDto) => void;
  onClose: () => void;
}) {
  const [draft, setDraft] = useState<SsoDraft>(EMPTY);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = (patch: Partial<SsoDraft>) => setDraft((d) => ({ ...d, ...patch }));

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const parsed = ssoRequest(draft);
    if (!parsed.ok) {
      setError(parsed.message);
      return;
    }
    setBusy(true);
    setError(null);
    api
      .createAdminSso(parsed.body)
      .then(onCreated)
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setBusy(false));
  };

  return (
    <Card title="Add provider" description="Connect your identity provider. Domain is optional.">
      <form className="adm-form" aria-label="Add provider" onSubmit={submit}>
        <div className="adm-form__grid">
          <label className="field">
            <span className="field__label">Protocol</span>
            <select
              className="field__input"
              value={draft.kind}
              onChange={(e) => set({ kind: e.target.value })}
            >
              {SSO_KINDS.map((k) => (
                <option key={k.value} value={k.value}>
                  {k.label}
                </option>
              ))}
            </select>
          </label>
          <label className="field">
            <span className="field__label">Name</span>
            <input
              className="field__input"
              placeholder="Microsoft Entra ID"
              value={draft.displayName}
              onChange={(e) => set({ displayName: e.target.value })}
            />
          </label>
          <label className="field">
            <span className="field__label">Issuer URL</span>
            <input
              className="field__input rai-mono"
              placeholder="https://login.microsoftonline.com/…/v2.0"
              value={draft.issuerUrl}
              onChange={(e) => set({ issuerUrl: e.target.value })}
            />
          </label>
          <label className="field">
            <span className="field__label">Client ID</span>
            <input
              className="field__input rai-mono"
              value={draft.clientId}
              onChange={(e) => set({ clientId: e.target.value })}
            />
          </label>
          <label className="field">
            <span className="field__label">Company domain</span>
            <input
              className="field__input rai-mono"
              placeholder="acme.co"
              value={draft.domain}
              onChange={(e) => set({ domain: e.target.value })}
            />
          </label>
        </div>
        {error ? (
          <p className="adm-live adm-live--danger" role="alert">
            {error}
          </p>
        ) : null}
        <div className="adm-form__actions">
          <Button size="sm" variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" size="sm" variant="primary" disabled={busy}>
            {busy ? "Adding…" : "Add provider"}
          </Button>
        </div>
      </form>
    </Card>
  );
}
