import type { DesignSystemDto, RantaiApi } from "@rantai/api-client";
import { Button, EmptyState, Eyebrow, Icon, Modal } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import { type Resource, failureCopy, failureOf, settle } from "../../lib/resource";
import {
  type DesignSystemDraft,
  EMPTY_DESIGN_SYSTEM,
  createDesignSystemFrom,
  loadDesignSystems,
  parseTokens,
  removeDesignSystem,
  tokenSummary,
  tokenSwatches,
} from "./designSystems";

export interface DesignSystemsPanelProps {
  api: RantaiApi;
  /** Preloaded list (tests); otherwise fetched on mount. */
  initialSystems?: DesignSystemDto[];
  initialCreateOpen?: boolean;
}

export function DesignSystemsPanel({
  api,
  initialSystems,
  initialCreateOpen = false,
}: DesignSystemsPanelProps) {
  const [systems, setSystems] = useState<Resource<DesignSystemDto[]>>(
    initialSystems ? { kind: "ready", data: initialSystems } : { kind: "loading" },
  );
  const [creating, setCreating] = useState(initialCreateOpen);
  const [confirming, setConfirming] = useState<DesignSystemDto | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialSystems) return;
    let active = true;
    void settle(() => loadDesignSystems(api)).then((r) => {
      if (active) setSystems(r);
    });
    return () => {
      active = false;
    };
  }, [api, initialSystems]);

  const list = systems.kind === "ready" ? systems.data : [];

  const change = async (op: () => Promise<DesignSystemDto[] | null>): Promise<boolean> => {
    setBusy(true);
    setError(null);
    try {
      const next = await op();
      if (next) setSystems({ kind: "ready", data: next });
      return next !== null;
    } catch (err) {
      setError(failureOf(err).message);
      return false;
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="pz-ds" aria-label="Design systems">
      <div className="pz-ds__head">
        <Eyebrow count={list.length}>Design systems</Eyebrow>
        <Button size="sm" icon={<Icon name="plus" size={14} />} onClick={() => setCreating(true)}>
          New design system
        </Button>
      </div>
      {error ? (
        <p className="pz-error" role="alert">
          {error}
        </p>
      ) : null}
      {systems.kind === "loading" ? <p className="pz-note">Loading design systems…</p> : null}
      {systems.kind === "error" ? (
        <div className="pz-state">
          <EmptyState
            icon="alert"
            title="Design systems didn't load"
            description={failureCopy(systems.reason)}
          />
        </div>
      ) : null}
      {systems.kind === "ready" && list.length === 0 ? (
        <div className="pz-state">
          <EmptyState
            icon="palette"
            title="No design systems yet"
            description="Save your brand's tokens and rules so every Prism starts on-brand."
          />
        </div>
      ) : null}
      {list.length > 0 ? (
        <ul className="pz-ds__grid">
          {list.map((d) => (
            <li key={d.id} className="pz-ds__card">
              <span className="pz-ds__swatches" aria-hidden="true">
                {tokenSwatches(d.tokensJson).map((c) => (
                  <span key={c} className="pz-ds__swatch" style={{ background: c }} />
                ))}
              </span>
              <b className="pz-ds__name">{d.name}</b>
              <span className="pz-card__meta">
                {tokenSummary(d.tokensJson).map((t) => (
                  <span key={t}>{t}</span>
                ))}
              </span>
              {d.warnings?.length ? (
                <p className="pz-ds__unused">Not used by Prisms: {d.warnings.join(", ")}</p>
              ) : null}
              {d.designRulesMd ? <p className="pz-ds__rules">{d.designRulesMd}</p> : null}
              <span className="pz-ds__foot">
                <span className="pz-muted">
                  Updated {new Date(d.updatedAt).toLocaleDateString()}
                </span>
                <Button
                  variant="ghost"
                  size="sm"
                  iconOnly
                  aria-label={`Delete ${d.name}`}
                  icon={<Icon name="x" size={14} />}
                  onClick={() => setConfirming(d)}
                />
              </span>
            </li>
          ))}
        </ul>
      ) : null}

      <NewDesignSystemModal
        open={creating}
        busy={busy}
        onClose={() => setCreating(false)}
        onCreate={async (draft) => {
          const ok = await change(() => createDesignSystemFrom(api, list, draft));
          if (ok) setCreating(false);
          return ok;
        }}
      />
      <Modal
        open={confirming !== null}
        onClose={() => setConfirming(null)}
        title="Delete design system?"
      >
        <p className="pz-note">
          <b>{confirming?.name}</b> will be removed. Existing Prisms keep their look.
        </p>
        <div className="pz-form__actions">
          <Button onClick={() => setConfirming(null)}>Cancel</Button>
          <Button
            variant="danger"
            disabled={busy}
            onClick={() => {
              const target = confirming;
              if (!target) return;
              void change(() => removeDesignSystem(api, list, target.id)).then(() =>
                setConfirming(null),
              );
            }}
          >
            Delete
          </Button>
        </div>
      </Modal>
    </div>
  );
}

function NewDesignSystemModal({
  open,
  busy,
  onClose,
  onCreate,
}: {
  open: boolean;
  busy: boolean;
  onClose: () => void;
  onCreate: (draft: DesignSystemDraft) => Promise<boolean>;
}) {
  const [draft, setDraft] = useState<DesignSystemDraft>(EMPTY_DESIGN_SYSTEM);
  const tokensOk = parseTokens(draft.tokens) !== null;
  const set = (patch: Partial<DesignSystemDraft>) => setDraft((d) => ({ ...d, ...patch }));

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!draft.name.trim() || !tokensOk) return;
    void onCreate(draft).then((ok) => {
      if (ok) setDraft(EMPTY_DESIGN_SYSTEM);
    });
  };

  return (
    <Modal open={open} onClose={onClose} title="New design system">
      <form className="pz-form" onSubmit={submit}>
        <label className="pz-field">
          <span>Name</span>
          <input
            value={draft.name}
            placeholder="Acme brand"
            onChange={(e) => set({ name: e.target.value })}
          />
        </label>
        <label className="pz-field">
          <span>Tokens (JSON)</span>
          <textarea
            className="pz-editor"
            rows={8}
            spellCheck={false}
            value={draft.tokens}
            onChange={(e) => set({ tokens: e.target.value })}
          />
        </label>
        {tokensOk ? null : <p className="pz-error">Tokens must be a JSON object.</p>}
        <label className="pz-field">
          <span>Design rules (Markdown, optional)</span>
          <textarea
            rows={4}
            value={draft.rules}
            placeholder={"- Headlines in sentence case\n- One accent colour per page"}
            onChange={(e) => set({ rules: e.target.value })}
          />
        </label>
        <div className="pz-form__actions">
          <Button onClick={onClose}>Cancel</Button>
          <Button
            type="submit"
            variant="primary"
            disabled={busy || !draft.name.trim() || !tokensOk}
          >
            {busy ? "Saving…" : "Create"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
