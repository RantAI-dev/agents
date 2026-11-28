import type { KbDto } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { EMPTY_KB_DRAFT, type KbDraft } from "./knowledge";

export interface KbCollectionsProps {
  kbs: readonly KbDto[];
  selectedId: string | null;
  busy: boolean;
  onSelect: (kb: KbDto) => void;
  onCreate: (draft: KbDraft) => Promise<boolean>;
  onDelete: (kb: KbDto) => void;
  onAsk?: ((kb: KbDto) => void) | undefined;
  /** Opens the create form initially (tests, empty workspaces). */
  defaultCreating?: boolean;
}

function NewKbForm({
  busy,
  onCreate,
  onCancel,
}: {
  busy: boolean;
  onCreate: (draft: KbDraft) => Promise<boolean>;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<KbDraft>(EMPTY_KB_DRAFT);
  return (
    <form
      className="kb-new"
      aria-label="New knowledge base"
      onSubmit={(event) => {
        event.preventDefault();
        void onCreate(draft).then((ok) => {
          if (ok) setDraft(EMPTY_KB_DRAFT);
        });
      }}
    >
      <label className="field">
        <span className="field__label">Name</span>
        <input
          className="field__input"
          value={draft.name}
          placeholder="Vendor contracts"
          onChange={(e) => setDraft({ ...draft, name: e.target.value })}
        />
      </label>
      <label className="field">
        <span className="field__label">Description</span>
        <input
          className="field__input"
          value={draft.description}
          placeholder="Optional"
          onChange={(e) => setDraft({ ...draft, description: e.target.value })}
        />
      </label>
      <div className="kb-new__actions">
        <Button size="sm" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          size="sm"
          variant="primary"
          type="submit"
          disabled={busy || draft.name.trim().length === 0}
        >
          Create
        </Button>
      </div>
    </form>
  );
}

/** Collections strip: every knowledge base with its document count and quick actions. */
export function KbCollections({
  kbs,
  selectedId,
  busy,
  onSelect,
  onCreate,
  onDelete,
  onAsk,
  defaultCreating = false,
}: KbCollectionsProps) {
  const [creating, setCreating] = useState(defaultCreating);
  return (
    <nav className="kb-cols" aria-label="Knowledge bases">
      <div className="kb-cols__head">
        <span className="kb-eyebrow">Collections</span>
        {creating ? null : (
          <Button
            size="sm"
            variant="ghost"
            icon={<Icon name="plus" size={14} />}
            onClick={() => setCreating(true)}
          >
            New knowledge base
          </Button>
        )}
      </div>
      {creating ? (
        <NewKbForm
          busy={busy}
          onCancel={() => setCreating(false)}
          onCreate={async (draft) => {
            const ok = await onCreate(draft);
            if (ok) setCreating(false);
            return ok;
          }}
        />
      ) : null}
      {kbs.length === 0 && !creating ? <p className="kb-note">No knowledge bases yet.</p> : null}
      <ul className="kb-cols__list">
        {kbs.map((kb) => {
          const selected = kb.id === selectedId;
          return (
            <li key={kb.id} className={cx("kb-col", selected && "is-selected")}>
              <button
                type="button"
                className="kb-col__main"
                aria-current={selected ? "true" : undefined}
                onClick={() => onSelect(kb)}
              >
                <span className="kb-col__tile" aria-hidden="true">
                  <Icon name="folder" size={14} />
                </span>
                <span className="kb-col__meta">
                  <span className="kb-col__name">{kb.name}</span>
                  {kb.description ? <span className="kb-col__desc">{kb.description}</span> : null}
                </span>
                <span
                  className="kb-col__count"
                  aria-label={`${kb.documentCount} ${kb.documentCount === 1 ? "document" : "documents"}`}
                >
                  {kb.documentCount}
                </span>
              </button>
              {selected ? (
                <div className="kb-col__acts">
                  {onAsk ? (
                    <Button
                      size="sm"
                      variant="secondary"
                      icon={<Icon name="sparkle" size={13} />}
                      onClick={() => onAsk(kb)}
                    >
                      Ask in chat
                    </Button>
                  ) : null}
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busy}
                    aria-label={`Delete ${kb.name}`}
                    onClick={() => onDelete(kb)}
                  >
                    Delete
                  </Button>
                </div>
              ) : null}
            </li>
          );
        })}
      </ul>
    </nav>
  );
}
