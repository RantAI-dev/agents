import type { IdentityProviderDto } from "@rantai/api-client";
import { Button, Modal, SelectMenu } from "@rantai/ui";
import { type FormEvent, useId, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf } from "../../../lib/resource";
import { EMPTY_SSO_DRAFT, SSO_KINDS, type SsoDraft, ssoRequest } from "../sso";

export function AddProviderModal({
  api,
  open,
  onCreated,
  onClose,
}: {
  api: RantaiApi;
  open: boolean;
  onCreated: (p: IdentityProviderDto) => void;
  onClose: () => void;
}) {
  const protocolId = useId();
  const protocolLabelId = useId();
  const [draft, setDraft] = useState<SsoDraft>(EMPTY_SSO_DRAFT);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const set = (patch: Partial<SsoDraft>) => setDraft((d) => ({ ...d, ...patch }));
  const onlyKind = SSO_KINDS.length === 1 ? SSO_KINDS[0] : null;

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
      .then((p) => {
        setDraft(EMPTY_SSO_DRAFT);
        onCreated(p);
      })
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setBusy(false));
  };

  return (
    <Modal open={open} onClose={onClose} title="Add provider">
      <form className="adm-form" aria-label="Add provider" onSubmit={submit}>
        <p className="adm-modal-lede">Connect your identity provider. Domain is optional.</p>
        <div className="adm-form__grid">
          <label className="field">
            <span className="field__label">Name</span>
            <input
              className="field__input"
              placeholder="Microsoft Entra ID"
              value={draft.displayName}
              onChange={(e) => set({ displayName: e.target.value })}
            />
          </label>
          <div className="field">
            {onlyKind ? (
              <span className="field__label" id={protocolLabelId}>
                Protocol
              </span>
            ) : (
              <label className="field__label" htmlFor={protocolId}>
                Protocol
              </label>
            )}
            {onlyKind ? (
              <p className="adm-static" aria-labelledby={protocolLabelId}>
                {onlyKind.label}
              </p>
            ) : (
              <SelectMenu
                id={protocolId}
                ariaLabel="Protocol"
                value={draft.kind}
                options={SSO_KINDS.map((k) => ({ value: k.value, label: k.label }))}
                onChange={(v) => set({ kind: v })}
              />
            )}
          </div>
          <label className="field adm-form__full">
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
    </Modal>
  );
}
