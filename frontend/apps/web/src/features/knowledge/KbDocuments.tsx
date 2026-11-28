import type { KbDocumentDto } from "@rantai/api-client";
import { Badge, Button, Icon, Segmented } from "@rantai/ui";
import { useState } from "react";
import {
  type DocDraft,
  EMPTY_DOC_DRAFT,
  SOURCE_TYPES,
  UPLOAD_ACCEPT,
  documentRequest,
  draftFromFile,
  snippetOf,
  statusOf,
} from "./knowledge";

export function DocumentRows({
  docs,
  busy,
  onDelete,
}: {
  docs: readonly KbDocumentDto[];
  busy: boolean;
  onDelete: (doc: KbDocumentDto) => void;
}) {
  if (docs.length === 0) {
    return <p className="kb-note">No documents yet. Paste text or upload a file to start.</p>;
  }
  return (
    <ul className="kb-docs">
      {docs.map((d) => {
        const status = statusOf(d.status);
        return (
          <li key={d.id} className="kb-doc">
            <span className="kb-doc__tile" aria-hidden="true">
              <Icon name="doc" size={15} />
            </span>
            <div className="kb-doc__body">
              <div className="kb-doc__line">
                <span className="kb-doc__title">{d.title}</span>
                <span className="kb-doc__file rai-mono">{d.filename}</span>
              </div>
              <div className="kb-doc__line kb-doc__meta">
                <Badge>{d.sourceType}</Badge>
                <span>
                  {d.pageCount} {d.pageCount === 1 ? "page" : "pages"}
                </span>
                <Badge tone={status.tone} dot>
                  {status.label}
                </Badge>
              </div>
              {d.status === "failed" && d.errorMessage ? (
                <p className="kb-doc__error">{d.errorMessage}</p>
              ) : (
                <p className="kb-doc__snippet">{snippetOf(d.contentText)}</p>
              )}
            </div>
            <Button
              size="sm"
              variant="ghost"
              iconOnly
              disabled={busy}
              aria-label={`Delete ${d.title}`}
              icon={<Icon name="x" size={14} />}
              onClick={() => onDelete(d)}
            />
          </li>
        );
      })}
    </ul>
  );
}

type AddMode = "paste" | "upload";

export function AddDocumentPanel({
  busy,
  onAdd,
  defaultMode = "paste",
}: {
  busy: boolean;
  onAdd: (draft: DocDraft) => Promise<boolean>;
  defaultMode?: AddMode;
}) {
  const [mode, setMode] = useState<AddMode>(defaultMode);
  const [draft, setDraft] = useState<DocDraft>(EMPTY_DOC_DRAFT);
  const [fileError, setFileError] = useState<string | null>(null);
  const ready = documentRequest(draft) !== null;
  const set = (patch: Partial<DocDraft>) => setDraft((d) => ({ ...d, ...patch }));

  return (
    <form
      className="kb-add"
      aria-label="Add document"
      onSubmit={(event) => {
        event.preventDefault();
        void onAdd(draft).then((ok) => {
          if (ok) setDraft(EMPTY_DOC_DRAFT);
        });
      }}
    >
      <div className="kb-add__head">
        <span className="kb-eyebrow">Add document</span>
        <Segmented
          label="How to add"
          value={mode}
          onChange={setMode}
          options={[
            { value: "paste", label: "Paste text" },
            { value: "upload", label: "Upload file" },
          ]}
        />
      </div>
      {mode === "upload" ? (
        <label className="kb-drop">
          <Icon name="doc" size={18} />
          <span>{draft.filename ? draft.filename : "Choose a .txt, .md, .json or .csv file"}</span>
          <input
            type="file"
            className="sr-only"
            accept={UPLOAD_ACCEPT}
            onChange={(event) => {
              const file = event.target.files?.[0];
              if (!file) return;
              draftFromFile(file).then(
                (next) => {
                  setDraft(next);
                  setFileError(null);
                },
                () => setFileError("That file couldn't be read as text."),
              );
            }}
          />
        </label>
      ) : null}
      {fileError ? <p className="kb-doc__error">{fileError}</p> : null}
      <div className="kb-add__grid">
        <label className="field">
          <span className="field__label">Title</span>
          <input
            className="field__input"
            value={draft.title}
            placeholder="Finance policy 2025"
            onChange={(e) => set({ title: e.target.value })}
          />
        </label>
        <label className="field">
          <span className="field__label">Filename</span>
          <input
            className="field__input rai-mono"
            value={draft.filename}
            placeholder="finance-policy.md"
            onChange={(e) => set({ filename: e.target.value })}
          />
        </label>
        <label className="field">
          <span className="field__label">Source type</span>
          <select
            className="field__input"
            value={draft.sourceType}
            onChange={(e) => set({ sourceType: e.target.value })}
          >
            {SOURCE_TYPES.map((t) => (
              <option key={t} value={t}>
                {t}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span className="field__label">Pages</span>
          <input
            className="field__input"
            type="number"
            min={1}
            value={draft.pageCount}
            onChange={(e) => set({ pageCount: e.target.value })}
          />
        </label>
      </div>
      <label className="field">
        <span className="field__label">Content</span>
        <textarea
          className="field__area kb-add__text"
          value={draft.contentText}
          placeholder="Paste text or markdown"
          rows={6}
          onChange={(e) => set({ contentText: e.target.value })}
        />
      </label>
      <div className="kb-add__actions">
        <Button type="submit" variant="primary" size="sm" disabled={busy || !ready}>
          Add to knowledge base
        </Button>
      </div>
    </form>
  );
}
