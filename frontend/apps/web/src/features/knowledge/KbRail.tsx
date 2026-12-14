import type { KbDto } from "@rantai/api-client";
import { Button, Icon, Modal, cx } from "@rantai/ui";
import { type ReactNode, useState } from "react";
import { EMPTY_KB_DRAFT, type KbDraft } from "./knowledge";

/** Enough to scan without a filter. */
const FILTER_FROM = 8;

/** The knowledge bases to choose from. Everything done to one lives in its own header. */
export function KbRail({
  kbs,
  selectedId,
  busy,
  onSelect,
  hasMore = false,
  onLoadMore,
}: {
  kbs: readonly KbDto[];
  selectedId: string | null;
  busy: boolean;
  onSelect: (kb: KbDto) => void;
  hasMore?: boolean;
  onLoadMore?: () => void;
}) {
  const [query, setQuery] = useState("");
  const needle = query.trim().toLowerCase();
  const shown = needle
    ? kbs.filter((kb) => `${kb.name} ${kb.description}`.toLowerCase().includes(needle))
    : kbs;
  return (
    <nav className="kb-rail" aria-label="Knowledge bases">
      {kbs.length >= FILTER_FROM ? (
        <label className="kb-filter">
          <Icon name="search" size={13} />
          <input
            type="search"
            aria-label="Filter knowledge bases"
            placeholder="Filter"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
      ) : null}
      {shown.length === 0 ? <p className="kb-note">No match.</p> : null}
      <ul className="kb-rail__list">
        {shown.map((kb) => {
          const selected = kb.id === selectedId;
          return (
            <li key={kb.id}>
              <button
                type="button"
                className={cx("kb-rail__item", selected && "is-selected")}
                aria-current={selected ? "true" : undefined}
                title={kb.name}
                onClick={() => onSelect(kb)}
              >
                <span className="kb-rail__name">{kb.name}</span>
                <span
                  className="kb-rail__count"
                  aria-label={`${kb.documentCount} ${kb.documentCount === 1 ? "document" : "documents"}`}
                >
                  {kb.documentCount}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      {hasMore && onLoadMore ? (
        <Button size="sm" variant="ghost" disabled={busy} onClick={onLoadMore}>
          Load more
        </Button>
      ) : null}
    </nav>
  );
}

/** Name and description of a knowledge base; the same fields create and rename. */
export function KbForm({
  initial = EMPTY_KB_DRAFT,
  submitLabel,
  busy,
  error = null,
  onSubmit,
  onCancel,
}: {
  initial?: KbDraft;
  submitLabel: string;
  busy: boolean;
  error?: string | null;
  onSubmit: (draft: KbDraft) => void;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<KbDraft>(initial);
  return (
    <form
      className="kb-form"
      onSubmit={(event) => {
        event.preventDefault();
        onSubmit(draft);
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
        <span className="field__label">Description (optional)</span>
        <input
          className="field__input"
          value={draft.description}
          onChange={(e) => setDraft({ ...draft, description: e.target.value })}
        />
      </label>
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      <div className="kb-form__actions">
        <Button variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" disabled={busy || !draft.name.trim()}>
          {submitLabel}
        </Button>
      </div>
    </form>
  );
}

/** Asks before something is gone for good. */
export function ConfirmDelete({
  title,
  children,
  busy,
  error = null,
  onConfirm,
  onClose,
}: {
  title: string;
  children: ReactNode;
  busy: boolean;
  error?: string | null;
  onConfirm: () => void;
  onClose: () => void;
}) {
  return (
    <Modal open title={title} onClose={onClose}>
      <div className="kb-form">
        <p className="kb-form__text">{children}</p>
        {error ? (
          <p className="kb-doc__error" role="alert">
            {error}
          </p>
        ) : null}
        <div className="kb-form__actions">
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="danger" disabled={busy} onClick={onConfirm}>
            Delete
          </Button>
        </div>
      </div>
    </Modal>
  );
}
