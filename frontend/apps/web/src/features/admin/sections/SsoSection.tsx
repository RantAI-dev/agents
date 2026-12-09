import type { IdentityProviderDto } from "@rantai/api-client";
import { Badge, Button, Card, Icon, Switch } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { type Resource, failureOf, settle } from "../../../lib/resource";
export { EMPTY_SSO_DRAFT, SSO_KINDS, type SsoDraft, ssoRequest } from "../sso";
import { SSO_KINDS } from "../sso";
import { LiveState } from "./LiveState";
import { PageHead } from "./PageHead";
import { AddProviderModal } from "./SsoProviderModal";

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
        title="Single sign-on"
        description="Let people sign in with your company account."
        actions={
          <Button
            variant="primary"
            size="sm"
            icon={<Icon name="plus" size={15} />}
            onClick={() => setAdding(true)}
          >
            Add provider
          </Button>
        }
      />
      <AddProviderModal
        api={api}
        open={adding}
        onClose={() => setAdding(false)}
        onCreated={(p) => {
          setProviders({ kind: "ready", data: [p, ...list.filter((x) => x.id !== p.id)] });
          setAdding(false);
        }}
      />
      {pending.map((p) => (
        <DomainCard key={p.id} api={api} provider={p} onVerified={replaceProvider} />
      ))}
      <Card headingLevel="h2" title="Sign-in providers">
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
          <div className="adm-tbl-wrap">
            <table className="adm-tbl">
              <thead>
                <tr>
                  <th scope="col">Provider</th>
                  <th scope="col">Protocol</th>
                  <th scope="col">Domains</th>
                  <th scope="col">Sign-in</th>
                </tr>
              </thead>
              <tbody>
                {list.map((p) => {
                  const needsDomain = !p.isEnabled && p.verifiedDomains.length === 0;
                  return (
                    <tr key={p.id}>
                      <td>
                        <span className="adm-person">
                          <b>{p.displayName}</b>
                          <span className="adm-person__email rai-mono">{p.clientId}</span>
                        </span>
                      </td>
                      <td>{SSO_KINDS.find((k) => k.value === p.kind)?.label ?? p.kind}</td>
                      <td className="rai-mono">
                        {[
                          ...p.verifiedDomains,
                          ...(p.pendingDomain ? [`${p.pendingDomain} (pending)`] : []),
                        ].join(", ") || "—"}
                      </td>
                      <td>
                        <span className="adm-sso-toggle">
                          <Switch
                            checked={p.isEnabled}
                            disabled={busyId === p.id || needsDomain}
                            label={`Sign in with ${p.displayName}`}
                            onCheckedChange={() => toggleEnabled(p)}
                          />
                          <span className="adm-sso-toggle__state">
                            {busyId === p.id
                              ? "Updating…"
                              : needsDomain
                                ? "Verify a domain first"
                                : p.isEnabled
                                  ? "On"
                                  : "Off"}
                          </span>
                        </span>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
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
