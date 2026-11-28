import type { RantaiApi } from "@rantai/api-client";
import { Badge, Button, Card, Modal } from "@rantai/ui";
import { useState } from "react";
import { failureOf } from "../../../lib/resource";

/** Typed confirmation: the admin must type the organization's name, never just click twice. */
export function erasureConfirmed(typed: string, orgName: string): boolean {
  const want = orgName.trim();
  return want.length > 0 && typed.trim() === want;
}

export function ErasureCard({ api, orgName }: { api: RantaiApi; orgName: string }) {
  const [open, setOpen] = useState(false);
  const [typed, setTyped] = useState("");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [requested, setRequested] = useState<{ state: string; at: string } | null>(null);
  const confirmName = orgName || "erase";

  const submit = () => {
    if (!erasureConfirmed(typed, confirmName)) return;
    setBusy(true);
    setError(null);
    api
      .requestTenantErasure(reason.trim() || undefined)
      .then((r) => {
        setRequested({ state: r.state, at: r.requestedAt });
        setOpen(false);
      })
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setBusy(false));
  };

  return (
    <Card
      title="Erase organization data"
      description="Permanently delete every chat, file, agent and Prism in this organization. This can't be undone."
      actions={
        requested ? (
          <Badge tone="warning" dot>
            Erasure {requested.state}
          </Badge>
        ) : null
      }
    >
      {requested ? (
        <output className="adm-live">
          Requested {new Date(requested.at).toLocaleString()}. Status: {requested.state}.
        </output>
      ) : (
        <div>
          <Button size="sm" variant="danger" onClick={() => setOpen(true)}>
            Request tenant erasure
          </Button>
        </div>
      )}
      <Modal open={open} onClose={() => setOpen(false)} title="Erase all organization data?">
        <form
          className="adm-form"
          onSubmit={(e) => {
            e.preventDefault();
            submit();
          }}
        >
          <p className="adm-live">
            Type <b>{confirmName}</b> to confirm. Everyone loses access once erasure runs.
          </p>
          <input
            className="field__input"
            aria-label="Type the organization name to confirm"
            value={typed}
            onChange={(e) => setTyped(e.target.value)}
          />
          <textarea
            className="field__input"
            rows={2}
            aria-label="Reason (optional)"
            placeholder="Reason (optional)"
            value={reason}
            onChange={(e) => setReason(e.target.value)}
          />
          {error ? (
            <p className="adm-live adm-live--danger" role="alert">
              {error}
            </p>
          ) : null}
          <div className="adm-form__actions">
            <Button size="sm" onClick={() => setOpen(false)}>
              Cancel
            </Button>
            <Button
              type="submit"
              size="sm"
              variant="danger"
              disabled={busy || !erasureConfirmed(typed, confirmName)}
            >
              {busy ? "Requesting…" : "Erase everything"}
            </Button>
          </div>
        </form>
      </Modal>
    </Card>
  );
}
