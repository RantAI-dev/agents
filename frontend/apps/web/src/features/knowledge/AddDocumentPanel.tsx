import { Button, Icon, Segmented, SelectMenu, cx } from "@rantai/ui";
import { type ReactNode, useState } from "react";
import "../../styles/kbStatus.css";
import {
  EMPTY_VERSION_DRAFT,
  type UploadSource,
  type VersionDraft,
  acceptFor,
  formatBytes,
} from "./kbUpload";
import { type DocDraft, EMPTY_DOC_DRAFT, SOURCE_TYPES, documentRequest } from "./knowledge";
import type { AddOutcome } from "./useKbDocuments";

type AddMode = "paste" | "upload";

export type DocSubmission =
  | { kind: "paste"; draft: DocDraft; version: VersionDraft }
  | { kind: "upload"; files: UploadSource[]; title: string; version: VersionDraft };

/** Optional fields, folded away until asked for. */
function Fold({
  label,
  set = 0,
  defaultOpen = false,
  children,
}: {
  label: string;
  /** How many of the hidden fields hold a value. */
  set?: number;
  defaultOpen?: boolean;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(defaultOpen);
  return (
    <div className={cx("kb-ver", open && "is-open")}>
      <button
        type="button"
        className="kb-ver__toggle"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
      >
        <Icon name="chevron-right" size={13} />
        {label}
        {set > 0 && !open ? <span className="kb-ver__count">{set} set</span> : null}
      </button>
      {open ? <div className="kb-add__grid">{children}</div> : null}
    </div>
  );
}

/** Doc key, version and effective dates. */
export function VersioningFields({
  value,
  onChange,
  defaultOpen = false,
}: {
  value: VersionDraft;
  onChange: (patch: Partial<VersionDraft>) => void;
  defaultOpen?: boolean;
}) {
  return (
    <Fold
      label="Versioning (optional)"
      set={Object.values(value).filter((v) => v.trim()).length}
      defaultOpen={defaultOpen}
    >
      <label className="field">
        <span className="field__label">Doc key</span>
        <input
          className="field__input rai-mono"
          value={value.docKey}
          placeholder="finance-policy"
          onChange={(e) => onChange({ docKey: e.target.value })}
        />
      </label>
      <label className="field">
        <span className="field__label">Version</span>
        <input
          className="field__input rai-mono"
          value={value.version}
          placeholder="2026.1"
          onChange={(e) => onChange({ version: e.target.value })}
        />
      </label>
      <label className="field">
        <span className="field__label">Effective from</span>
        <input
          className="field__input"
          type="date"
          value={value.effectiveFrom}
          onChange={(e) => onChange({ effectiveFrom: e.target.value })}
        />
      </label>
      <label className="field">
        <span className="field__label">Effective to</span>
        <input
          className="field__input"
          type="date"
          value={value.effectiveTo}
          onChange={(e) => onChange({ effectiveTo: e.target.value })}
        />
      </label>
    </Fold>
  );
}

function uploadLabel(count: number): string {
  return count > 1 ? `Upload ${count} files` : "Upload";
}

export function AddDocumentPanel({
  busy,
  onAdd,
  defaultMode = "upload",
  initialFiles = [],
  progress = null,
  error = null,
  defaultDetails = false,
  accept = acceptFor(null),
  formatCount,
  maxFileBytes,
}: {
  busy: boolean;
  /** Resolves to `true`, or to the files that failed so they stay selected for another try. */
  onAdd: (submission: DocSubmission) => Promise<AddOutcome>;
  defaultMode?: AddMode;
  /** Files dropped on the library before the form opened. */
  initialFiles?: File[];
  /** What is being uploaded right now. */
  progress?: string | null;
  error?: string | null;
  /** Opens the paste form's file details (tests). */
  defaultDetails?: boolean;
  /** The `accept` list for the file input, from the engine's supported extensions. */
  accept?: string;
  formatCount?: number;
  maxFileBytes?: number;
}) {
  const [mode, setMode] = useState<AddMode>(defaultMode);
  const [draft, setDraft] = useState<DocDraft>(EMPTY_DOC_DRAFT);
  const [files, setFiles] = useState<File[]>(initialFiles);
  const [dragging, setDragging] = useState(false);
  const [title, setTitle] = useState("");
  const [version, setVersion] = useState<VersionDraft>(EMPTY_VERSION_DRAFT);
  const set = (patch: Partial<DocDraft>) => setDraft((d) => ({ ...d, ...patch }));
  const oversized = maxFileBytes ? files.filter((f) => f.size > maxFileBytes) : [];
  const tooBig = oversized.length > 0;
  const ready = mode === "upload" ? files.length > 0 && !tooBig : documentRequest(draft) !== null;

  const submit = (): Promise<AddOutcome> =>
    mode === "upload" && files.length > 0
      ? onAdd({ kind: "upload", files, title: files.length === 1 ? title : "", version })
      : onAdd({ kind: "paste", draft, version });

  return (
    <form
      className="kb-add"
      aria-label="Add document"
      onSubmit={(event) => {
        event.preventDefault();
        void submit().then((out) => {
          if (Array.isArray(out)) setFiles((cur) => cur.filter((f) => out.includes(f)));
          if (out !== true) return;
          setDraft(EMPTY_DOC_DRAFT);
          setFiles([]);
          setTitle("");
          setVersion(EMPTY_VERSION_DRAFT);
        });
      }}
    >
      <Segmented
        className="kb-add__mode"
        label="How to add"
        value={mode}
        onChange={setMode}
        options={[
          { value: "upload", label: "Upload files" },
          { value: "paste", label: "Paste text" },
        ]}
      />
      {mode === "upload" ? (
        <>
          <label
            className={cx("kb-drop", files.length > 0 && "has-file", dragging && "is-dragging")}
            onDragOver={(e) => {
              e.preventDefault();
              setDragging(true);
            }}
            onDragLeave={() => setDragging(false)}
            onDrop={(e) => {
              e.preventDefault();
              setDragging(false);
              const dropped = Array.from(e.dataTransfer.files ?? []);
              if (dropped.length > 0) setFiles(dropped);
            }}
          >
            <Icon name="upload" size={22} />
            {files.length === 1 && files[0] ? (
              <span className="kb-drop__file">
                <span className="kb-drop__name">{files[0].name}</span>
                <span className="kb-drop__size rai-mono">{formatBytes(files[0].size)}</span>
              </span>
            ) : files.length > 1 ? (
              <span className="kb-drop__file">
                <span className="kb-drop__name">{files.length} files selected</span>
                <span className="kb-drop__size rai-mono">
                  {formatBytes(files.reduce((sum, f) => sum + f.size, 0))}
                </span>
              </span>
            ) : (
              <span>
                Drop files here or click to browse
                <span className="kb-drop__hint">
                  {[
                    formatCount ? `${formatCount} formats` : "",
                    maxFileBytes ? `up to ${formatBytes(maxFileBytes)} each` : "",
                  ]
                    .filter(Boolean)
                    .join(", ")}
                </span>
              </span>
            )}
            <input
              type="file"
              multiple
              className="sr-only"
              accept={accept}
              onChange={(event) => {
                setFiles(Array.from(event.target.files ?? []));
              }}
            />
          </label>
          {tooBig && maxFileBytes ? (
            <p className="kb-doc__error">
              Over the {formatBytes(maxFileBytes)} limit: {oversized.map((f) => f.name).join(", ")}.
            </p>
          ) : null}
          {files.length <= 1 ? (
            <label className="field">
              <span className="field__label">Title</span>
              <input
                className="field__input"
                value={title}
                placeholder={
                  files[0] ? files[0].name.replace(/\.[^.]+$/, "") : "Defaults to the filename"
                }
                onChange={(e) => setTitle(e.target.value)}
              />
            </label>
          ) : null}
        </>
      ) : (
        <>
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
            <span className="field__label">Content</span>
            <textarea
              className="field__area kb-add__text"
              value={draft.contentText}
              placeholder="Paste text or markdown"
              rows={10}
              onChange={(e) => set({ contentText: e.target.value })}
            />
          </label>
          <Fold label="File details (optional)" defaultOpen={defaultDetails}>
            <label className="field">
              <span className="field__label">Filename</span>
              <input
                className="field__input"
                value={draft.filename}
                placeholder="finance-policy.md"
                onChange={(e) => set({ filename: e.target.value })}
              />
            </label>
            <div className="field">
              <span className="field__label">Source type</span>
              <SelectMenu
                ariaLabel="Source type"
                value={draft.sourceType}
                options={SOURCE_TYPES.map((t) => ({ value: t, label: t }))}
                onChange={(v) => set({ sourceType: v })}
              />
            </div>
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
          </Fold>
        </>
      )}
      <VersioningFields value={version} onChange={(p) => setVersion((v) => ({ ...v, ...p }))} />
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      <div className="kb-add__actions">
        <output className="kb-add__progress">{progress}</output>
        <Button type="submit" variant="primary" disabled={busy || !ready}>
          {mode === "upload" ? uploadLabel(files.length) : "Add text"}
        </Button>
      </div>
    </form>
  );
}
