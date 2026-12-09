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
  onRename?: ((kb: KbDto, draft: KbDraft) => Promise<boolean>) | undefined;
  onShare?: ((kb: KbDto) => void) | undefined;
  onDelete: (kb: KbDto) => void;
  onAsk?: ((kb: KbDto) => void) | undefined;
  /** Opens the create form initially (tests, empty workspaces). */
  defaultCreating?: boolean;
  hasMore?: boolean;
  onLoadMore?: () => void;
  /** Controlled create form, for hosts that put "New knowledge base" in their own header. */
  creating?: boolean;
  onCreatingChange?: (creating: boolean) => void;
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

/** Collections strip: search, create, select, safe confirmed delete, and cursor continuation. */
export function KbCollections({
  kbs,
  selectedId,
  busy,
  onSelect,
  onCreate,
  onRename,
  onShare,
  onDelete,
  onAsk,
  defaultCreating = false,
  hasMore = false,
  onLoadMore,
  creating: creatingProp,
  onCreatingChange,
}: KbCollectionsProps) {
  const [creatingState, setCreatingState] = useState(defaultCreating);
  const controlled = creatingProp !== undefined;
  const creating = controlled ? creatingProp : creatingState;
  const setCreating = (next: boolean) => {
    if (!controlled) setCreatingState(next);
    onCreatingChange?.(next);
  };
  const [query, setQuery] = useState("");
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editDraft, setEditDraft] = useState<KbDraft>(EMPTY_KB_DRAFT);
  const needle = query.trim().toLowerCase();
  const shown = needle
    ? kbs.filter((kb) => `${kb.name} ${kb.description}`.toLowerCase().includes(needle))
    : kbs;

  return (
    <nav className="kb-cols" aria-label="Knowledge bases">
      <div className="kb-cols__head">
        <span className="kb-eyebrow">Collections</span>
        {creating || controlled ? null : (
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
      {kbs.length > 3 ? (
        <label className="kb-filter">
          <Icon name="search" size={13} />
          <input
            type="search"
            aria-label="Filter knowledge bases"
            placeholder="Filter collections…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
      ) : null}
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
      {kbs.length > 0 && shown.length === 0 ? (
        <p className="kb-note">No matching collections.</p>
      ) : null}
      <ul className="kb-cols__list">
        {shown.map((kb) => {
          const selected = kb.id === selectedId;
          const confirming = confirmDeleteId === kb.id;
          return (
            <li key={kb.id} className={cx("kb-col", selected && "is-selected")}>
              <button
                type="button"
                className="kb-col__main"
                aria-current={selected ? "true" : undefined}
                onClick={() => {
                  setConfirmDeleteId(null);
                  onSelect(kb);
                }}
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
                  {editingId === kb.id && onRename ? (
                    <form
                      className="kb-new"
                      aria-label={`Rename ${kb.name}`}
                      onSubmit={(event) => {
                        event.preventDefault();
                        void onRename(kb, editDraft).then((ok) => {
                          if (ok) setEditingId(null);
                        });
                      }}
                    >
                      <input
                        className="field__input"
                        aria-label="Collection name"
                        value={editDraft.name}
                        onChange={(e) => setEditDraft({ ...editDraft, name: e.target.value })}
                      />
                      <input
                        className="field__input"
                        aria-label="Collection description"
                        placeholder="Description (optional)"
                        value={editDraft.description}
                        onChange={(e) =>
                          setEditDraft({ ...editDraft, description: e.target.value })
                        }
                      />
                      <div className="kb-new__actions">
                        <Button size="sm" variant="ghost" onClick={() => setEditingId(null)}>
                          Cancel
                        </Button>
                        <Button
                          size="sm"
                          variant="primary"
                          type="submit"
                          disabled={busy || editDraft.name.trim().length === 0}
                        >
                          Save
                        </Button>
                      </div>
                    </form>
                  ) : confirming ? (
                    <>
                      <span className="kb-note">
                        Delete {kb.documentCount} {kb.documentCount === 1 ? "doc" : "docs"}?
                      </span>
                      <Button
                        size="sm"
                        variant="danger"
                        disabled={busy}
                        onClick={() => {
                          setConfirmDeleteId(null);
                          onDelete(kb);
                        }}
                      >
                        Confirm
                      </Button>
                      <Button size="sm" variant="ghost" onClick={() => setConfirmDeleteId(null)}>
                        Cancel
                      </Button>
                    </>
                  ) : (
                    <>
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
                      {onShare && kb.canManageAccess !== false ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          onClick={() => onShare(kb)}
                        >
                          Share
                        </Button>
                      ) : null}
                      {onRename && kb.canEdit !== false ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          onClick={() => {
                            setEditingId(kb.id);
                            setEditDraft({ name: kb.name, description: kb.description });
                          }}
                        >
                          Rename
                        </Button>
                      ) : null}
                      {kb.canEdit !== false ? (
                        <Button
                          size="sm"
                          variant="ghost"
                          disabled={busy}
                          aria-label={`Delete ${kb.name}`}
                          onClick={() => setConfirmDeleteId(kb.id)}
                        >
                          Delete
                        </Button>
                      ) : null}
                    </>
                  )}
                </div>
              ) : null}
            </li>
          );
        })}
      </ul>
      {hasMore && onLoadMore ? (
        <Button size="sm" variant="ghost" disabled={busy} onClick={onLoadMore}>
          Load more collections
        </Button>
      ) : null}
    </nav>
  );
}
