import type { AccessCheckResponse, AdminUserRow } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, SelectMenu, cx } from "@rantai/ui";
import { type FormEvent, useId, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf, useResource } from "../../../lib/resource";
import {
  AUTHZ_LAYERS,
  type AccessCheckDraft,
  REQUIRED_LEVELS,
  RESOURCE_KINDS,
  type RequiredLevel,
  accessCheckRequest,
  decisionCopy,
  runAccessCheck,
} from "../accessCheck";
import { LEVEL_LABEL, RESOURCE_LABEL } from "../roles";

export interface AccessCheckModalProps {
  api: RantaiApi;
  open: boolean;
  onClose: () => void;
  /** Feature keys from the caller's capabilities, offered as the feature picker. */
  features: readonly string[];
  /** The caller's tenant, the default resource for a tenant-level check. */
  tenantId: string;
}

/** Dry run of the five access layers for one person and one action. Nothing is changed. */
export function AccessCheckModal({
  api,
  open,
  onClose,
  features,
  tenantId,
}: AccessCheckModalProps) {
  const personId = useId();
  const featureId = useId();
  const levelId = useId();
  const resourceKindId = useId();
  const [users] = useResource(
    (load: boolean) => (load ? api.listAdminUsers() : Promise.resolve({ data: [] })),
    open,
  );
  const people: AdminUserRow[] = users.kind === "ready" ? users.data.data : [];
  const [draft, setDraft] = useState<AccessCheckDraft>({
    userId: "",
    featureKey: features[0] ?? "",
    permission: "",
    resourceKind: "tenant",
    resourceId: tenantId,
    requiredLevel: "view",
    targetOrgUnitId: "",
  });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [result, setResult] = useState<AccessCheckResponse | null>(null);
  const set = (patch: Partial<AccessCheckDraft>) => {
    setResult(null);
    setDraft((d) => ({ ...d, ...patch }));
  };
  const userId = draft.userId || people[0]?.userId || "";
  const featureKey = draft.featureKey || features[0] || "";
  const resourceId = draft.resourceId || tenantId;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    const parsed = accessCheckRequest({ ...draft, userId, featureKey, resourceId });
    if (!parsed.ok) {
      setError(parsed.message);
      return;
    }
    setBusy(true);
    setError(null);
    runAccessCheck(api, parsed.body)
      .then(setResult)
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setBusy(false));
  };

  const copy = result ? decisionCopy(result.decision) : null;
  return (
    <Modal open={open} onClose={onClose} title="Test access" size="lg">
      <form className="adm-form" aria-label="Test access" onSubmit={submit}>
        <p className="adm-modal-lede">
          A dry run of the five access layers for one person and one action. Nothing changes.
        </p>
        <div className="check-form check-form--live">
          <div className="field">
            <label className="field__label" htmlFor={personId}>
              Person
            </label>
            {people.length > 0 ? (
              <SelectMenu
                id={personId}
                ariaLabel="Person"
                value={userId}
                options={people.map((p) => ({
                  value: p.userId,
                  label: p.displayName,
                  hint: p.roleSlug,
                }))}
                onChange={(v) => set({ userId: v })}
              />
            ) : (
              <input
                id={personId}
                className="field__input rai-mono"
                placeholder="User ID"
                value={draft.userId}
                onChange={(e) => set({ userId: e.target.value })}
              />
            )}
          </div>
          <div className="field">
            <label className="field__label" htmlFor={featureId}>
              Feature
            </label>
            {features.length > 0 ? (
              <SelectMenu
                id={featureId}
                ariaLabel="Feature"
                value={featureKey}
                options={features.map((f) => ({ value: f, label: f }))}
                onChange={(v) => set({ featureKey: v })}
              />
            ) : (
              <input
                id={featureId}
                className="field__input rai-mono"
                placeholder="admin"
                value={draft.featureKey}
                onChange={(e) => set({ featureKey: e.target.value })}
              />
            )}
          </div>
          <label className="field">
            <span className="field__label">Permission</span>
            <input
              className="field__input rai-mono"
              placeholder="users.read"
              value={draft.permission}
              onChange={(e) => set({ permission: e.target.value })}
            />
          </label>
          <div className="field">
            <label className="field__label" htmlFor={levelId}>
              Level
            </label>
            <SelectMenu
              id={levelId}
              ariaLabel="Level"
              value={draft.requiredLevel}
              options={REQUIRED_LEVELS.map((l) => ({ value: l, label: LEVEL_LABEL[l] ?? l }))}
              onChange={(v) => set({ requiredLevel: v as RequiredLevel })}
            />
          </div>
          <div className="field">
            <label className="field__label" htmlFor={resourceKindId}>
              Resource
            </label>
            <SelectMenu
              id={resourceKindId}
              ariaLabel="Resource"
              value={draft.resourceKind}
              options={RESOURCE_KINDS.map((k) => ({ value: k, label: RESOURCE_LABEL[k] ?? k }))}
              onChange={(v) =>
                set({
                  resourceKind: v,
                  resourceId: v === "tenant" ? tenantId : "",
                })
              }
            />
          </div>
          <label className="field">
            <span className="field__label">Resource ID</span>
            <input
              className="field__input rai-mono"
              value={draft.resourceId}
              placeholder={draft.resourceKind === "tenant" ? tenantId : "Resource ID"}
              onChange={(e) => set({ resourceId: e.target.value })}
            />
          </label>
        </div>
        {error ? (
          <p className="adm-live adm-live--danger" role="alert">
            {error}
          </p>
        ) : null}
        {result && copy ? (
          <output
            className={cx("check-result", result.allowed ? "is-yes" : "is-no")}
            data-decision={result.decision}
          >
            <b>
              <Icon name={result.allowed ? "check" : "x"} size={16} />
              {copy.title}
              <Badge tone={copy.tone}>{result.decision}</Badge>
            </b>
            <span>{copy.detail}</span>
            <ol className="check-layers" aria-label="Layers checked">
              {AUTHZ_LAYERS.map((l, i) => (
                <li key={l}>
                  <span className="check-steps__layer">L{i + 1}</span> {l}
                </li>
              ))}
            </ol>
          </output>
        ) : null}
        <div className="adm-form__actions">
          <Button size="sm" variant="ghost" onClick={onClose}>
            Close
          </Button>
          <Button type="submit" size="sm" variant="primary" disabled={busy}>
            {busy ? "Checking…" : "Run check"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
