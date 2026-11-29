import type { AgentGrantDto, RantaiApi } from "@rantai/api-client";
import { Button, Eyebrow, Icon, Segmented, Switch } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import { failureOf } from "../../lib/resource";
import { type AgentDraft, RISK_TIERS } from "./agentDraft";
import {
  type AccessData,
  GRANT_LEVELS,
  type GrantLevel,
  asGrantLevel,
  grantAccess,
  loadAccess,
  revokeAccess,
} from "./agentsApi";

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);
const KIND_LABEL: Record<string, string> = {
  user: "Person",
  org_unit: "Team",
  tenant: "Workspace",
};

export interface AccessPaneProps {
  api: RantaiApi;
  agentId: string;
  draft: AgentDraft;
  onChange: (draft: AgentDraft) => void;
  onDelete: () => void;
  deleting: boolean;
  canDelete?: boolean;
  /** Preloaded grants (tests); otherwise fetched on mount. */
  initialAccess?: AccessData;
}

export function AccessPane({
  api,
  agentId,
  draft,
  onChange,
  onDelete,
  deleting,
  canDelete = true,
  initialAccess,
}: AccessPaneProps) {
  const [access, setAccess] = useState<AccessData | null>(initialAccess ?? null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialAccess) return;
    let active = true;
    loadAccess(api, agentId)
      .then((a) => {
        if (active) setAccess(a);
      })
      .catch((err) => {
        if (active) setError(failureOf(err).message);
      });
    return () => {
      active = false;
    };
  }, [api, agentId, initialAccess]);

  const change = (op: (grants: readonly AgentGrantDto[]) => Promise<AgentGrantDto[]>) => {
    if (!access) return Promise.resolve(false);
    setBusy(true);
    setError(null);
    return op(access.grants)
      .then((grants) => {
        setAccess({ ...access, grants });
        return true;
      })
      .catch((err) => {
        setError(failureOf(err).message);
        return false;
      })
      .finally(() => setBusy(false));
  };

  const tenantId = access?.tenantId ?? null;
  const everyone = access?.grants.find((g) => g.principalKind === "tenant") ?? null;
  const shared = access?.grants.filter((g) => g.principalKind !== "tenant") ?? [];

  const setEveryone = (on: boolean) => {
    if (!tenantId) return;
    void change((g) =>
      on
        ? grantAccess(api, agentId, g, {
            principalKind: "tenant",
            principalId: tenantId,
            accessLevel: "view",
          })
        : revokeAccess(api, agentId, g, everyone?.principalId ?? tenantId),
    );
  };

  return (
    <div className="ag-pane">
      <div className="ag-field">
        <span>Risk tier</span>
        <Segmented
          label="Risk tier"
          options={RISK_TIERS.map((t) => ({ value: t, label: cap(t) }))}
          value={draft.riskTier}
          onChange={(v) => onChange({ ...draft, riskTier: v })}
        />
      </div>

      <div className="ag-group">
        <div className="ag-switch-row">
          <span className="ag-switch-row__text">
            <b>Everyone in workspace</b>
            <span>Anyone in your workspace can use it once published.</span>
          </span>
          <Switch
            checked={everyone !== null}
            disabled={busy || access === null || tenantId === null}
            label="Everyone in workspace"
            onCheckedChange={setEveryone}
          />
        </div>
      </div>

      <div className="ag-field">
        <Eyebrow count={shared.length}>Shared with</Eyebrow>
        {access === null && !error ? <span className="ag-muted">Loading access…</span> : null}
        {access && shared.length === 0 ? (
          <span className="ag-muted">Only you and workspace admins can edit it.</span>
        ) : null}
        <ul className="ag-list" aria-label="Agent access">
          {shared.map((g) => (
            <GrantRow
              key={g.principalId}
              grant={g}
              busy={busy}
              onLevel={(level) =>
                void change((all) =>
                  grantAccess(api, agentId, all, {
                    principalKind: g.principalKind,
                    principalId: g.principalId,
                    accessLevel: level,
                  }),
                )
              }
              onRemove={() => void change((all) => revokeAccess(api, agentId, all, g.principalId))}
            />
          ))}
        </ul>
        {access ? (
          <AddGrantForm
            access={access}
            busy={busy}
            onAdd={(body) => change((all) => grantAccess(api, agentId, all, body))}
          />
        ) : null}
        {error ? (
          <p className="ag-error" role="alert">
            {error}
          </p>
        ) : null}
      </div>

      {canDelete ? (
        <div className="ag-danger">
          <span className="ag-switch-row__text">
            <b>Delete agent</b>
            <span>Removes every version. Chats that used it stay.</span>
          </span>
          <Button variant="danger" size="sm" disabled={deleting} onClick={onDelete}>
            {deleting ? "Deleting…" : "Delete"}
          </Button>
        </div>
      ) : (
        <div className="ag-group">
          <div className="ag-switch-row">
            <span className="ag-switch-row__text">
              <b>Workspace default</b>
              <span>
                You can customize this agent&apos;s instructions, model, knowledge bases, and tools,
                but it cannot be deleted.
              </span>
            </span>
          </div>
        </div>
      )}
    </div>
  );
}

function GrantRow({
  grant,
  busy,
  onLevel,
  onRemove,
}: {
  grant: AgentGrantDto;
  busy: boolean;
  onLevel: (level: GrantLevel) => void;
  onRemove: () => void;
}) {
  const name = grant.label || grant.principalId;
  return (
    <li className="ag-list__row ag-grant">
      <span className="ag-list__text">
        <b>{name}</b>
        <span>{KIND_LABEL[grant.principalKind] ?? grant.principalKind}</span>
      </span>
      <select
        className="ag-grant__level"
        aria-label={`Access for ${name}`}
        value={asGrantLevel(grant.accessLevel)}
        disabled={busy}
        onChange={(e) => onLevel(asGrantLevel(e.target.value))}
      >
        {GRANT_LEVELS.map((l) => (
          <option key={l.value} value={l.value}>
            {l.label}
          </option>
        ))}
      </select>
      <Button
        variant="ghost"
        size="sm"
        iconOnly
        disabled={busy}
        aria-label={`Remove ${name}`}
        icon={<Icon name="x" size={14} />}
        onClick={onRemove}
      />
    </li>
  );
}

function AddGrantForm({
  access,
  busy,
  onAdd,
}: {
  access: AccessData;
  busy: boolean;
  onAdd: (body: {
    principalKind: string;
    principalId: string;
    accessLevel: string;
  }) => Promise<boolean>;
}) {
  const granted = new Set(access.grants.map((g) => g.principalId));
  const options = access.principals.filter((p) => !granted.has(p.id));
  const [principal, setPrincipal] = useState("");
  const [level, setLevel] = useState<GrantLevel>("view");
  // Without the admin directory there is nothing to pick from, so a user ID is typed instead.
  const picking = access.principals.length > 0;
  const chosen = picking ? options.find((p) => p.id === principal) : null;
  const typed = principal.trim();
  const ready = picking ? Boolean(chosen) : typed.length > 0;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!ready) return;
    void onAdd({
      principalKind: chosen?.kind ?? "user",
      principalId: chosen?.id ?? typed,
      accessLevel: level,
    }).then((ok) => {
      if (ok) setPrincipal("");
    });
  };

  return (
    <form className="ag-inline ag-grant-add" aria-label="Share agent" onSubmit={submit}>
      {picking ? (
        <select
          aria-label="Person or team"
          value={principal}
          onChange={(e) => setPrincipal(e.target.value)}
        >
          <option value="">Add a person or team…</option>
          {options.map((p) => (
            <option key={p.id} value={p.id}>
              {p.label} · {KIND_LABEL[p.kind]}
            </option>
          ))}
        </select>
      ) : (
        <input
          aria-label="User ID"
          placeholder="User ID"
          value={principal}
          onChange={(e) => setPrincipal(e.target.value)}
        />
      )}
      <select
        aria-label="Access level"
        value={level}
        onChange={(e) => setLevel(asGrantLevel(e.target.value))}
      >
        {GRANT_LEVELS.map((l) => (
          <option key={l.value} value={l.value}>
            {l.label}
          </option>
        ))}
      </select>
      <Button
        size="sm"
        type="submit"
        disabled={busy || !ready}
        icon={<Icon name="plus" size={14} />}
      >
        Share
      </Button>
    </form>
  );
}
