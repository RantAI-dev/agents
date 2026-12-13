import type { KbDocumentDto } from "@rantai/api-client";
import { Badge, Button, Icon, Segmented, SelectMenu, cx } from "@rantai/ui";
import { useState } from "react";
import "../../styles/kbStatus.css";
import {
  EMPTY_VERSION_DRAFT,
  type JobView,
  type UploadSource,
  type VersionDraft,
  acceptFor,
  formatBytes,
  jobLabel,
  jobPercent,
  versionPill,
} from "./kbUpload";
import {
  type DocDraft,
  EMPTY_DOC_DRAFT,
  SOURCE_TYPES,
  documentRequest,
  snippetOf,
  statusOf,
} from "./knowledge";

/** Live ingest progress: a determinate bar when the engine reports progress, a sweep otherwise. */
export function JobProgress({ job }: { job: JobView | undefined }) {
  const pct = job ? jobPercent(job) : null;
  const label = job ? jobLabel(job) : "queued";
  return (
    <output className="kb-job" aria-label={`Indexing: ${label}`}>
      <span className={cx("kb-job__track", pct === null && "is-indeterminate")} aria-hidden="true">
        <i style={pct === null ? undefined : { width: `${pct}%` }} />
      </span>
      <span className="kb-job__label rai-mono">{label}</span>
    </output>
  );
}

export function DocumentRows({
  docs,
  busy,
  onDelete,
  jobs = {},
  onRetry,
  onInspect,
}: {
  docs: readonly KbDocumentDto[];
  busy: boolean;
  onDelete: (doc: KbDocumentDto) => void;
  /** Latest job state per document id, from polling. */
  jobs?: Readonly<Record<string, JobView>>;
  onRetry?: (doc: KbDocumentDto) => void;
  onInspect?: (doc: KbDocumentDto) => void;
}) {
  if (docs.length === 0) {
    return <p className="kb-note">No documents yet. Paste text or upload a file to start.</p>;
  }
  return (
    <DocumentRowList
      docs={docs}
      busy={busy}
      onDelete={onDelete}
      jobs={jobs}
      onRetry={onRetry}
      onInspect={onInspect}
    />
  );
}

function DocumentRowList({
  docs,
  busy,
  onDelete,
  jobs,
  onRetry,
  onInspect,
}: {
  docs: readonly KbDocumentDto[];
  busy: boolean;
  onDelete: (doc: KbDocumentDto) => void;
  jobs: Readonly<Record<string, JobView>>;
  onRetry?: ((doc: KbDocumentDto) => void) | undefined;
  onInspect?: ((doc: KbDocumentDto) => void) | undefined;
}) {
  const [confirmId, setConfirmId] = useState<string | null>(null);
  return (
    <ul className="kb-docs">
      {docs.map((d) => {
        const status = statusOf(d.status);
        const version = versionPill(d.docVersion);
        const indexing = d.status === "indexing";
        const confirming = confirmId === d.id;
        return (
          <li key={d.id} className="kb-doc">
            <span className="kb-doc__tile" aria-hidden="true">
              <Icon name="doc" size={15} />
            </span>
            <div className="kb-doc__body">
              <div className="kb-doc__line">
                {onInspect ? (
                  <button
                    type="button"
                    className="kb-doc__title kb-doc__open"
                    onClick={() => onInspect(d)}
                  >
                    {d.title}
                  </button>
                ) : (
                  <span className="kb-doc__title">{d.title}</span>
                )}
                {version ? <span className="kb-doc__version rai-mono">{version}</span> : null}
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
                {d.docKey ? <span className="rai-mono">{d.docKey}</span> : null}
              </div>
              {indexing && d.ingestJobId ? <JobProgress job={jobs[d.id]} /> : null}
              {/* A ready document keeps the message of a reindex that failed. */}
              {!indexing && d.errorMessage ? (
                <p className="kb-doc__error">{d.errorMessage}</p>
              ) : null}
              {d.status === "failed" && d.errorMessage ? null : !indexing || d.contentText ? (
                <p className="kb-doc__snippet">{snippetOf(d.contentText)}</p>
              ) : null}
            </div>
            <div className="kb-doc__acts">
              {confirming ? (
                <>
                  <Button
                    size="sm"
                    variant="danger"
                    disabled={busy}
                    onClick={() => {
                      setConfirmId(null);
                      onDelete(d);
                    }}
                  >
                    Delete
                  </Button>
                  <Button size="sm" variant="ghost" onClick={() => setConfirmId(null)}>
                    Cancel
                  </Button>
                </>
              ) : (
                <>
                  {d.status === "failed" && d.ingestJobId && onRetry ? (
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={busy}
                      icon={<Icon name="history" size={13} />}
                      onClick={() => onRetry(d)}
                    >
                      Retry
                    </Button>
                  ) : null}
                  {onInspect ? (
                    <Button
                      size="sm"
                      variant="ghost"
                      iconOnly
                      aria-label={`Inspect ${d.title}`}
                      icon={<Icon name="search" size={14} />}
                      onClick={() => onInspect(d)}
                    />
                  ) : null}
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    disabled={busy}
                    aria-label={`Delete ${d.title}`}
                    icon={<Icon name="x" size={14} />}
                    onClick={() => setConfirmId(d.id)}
                  />
                </>
              )}
            </div>
          </li>
        );
      })}
    </ul>
  );
}

type AddMode = "paste" | "upload";

export type DocSubmission =
  | { kind: "paste"; draft: DocDraft; version: VersionDraft }
  | { kind: "upload"; files: UploadSource[]; title: string; version: VersionDraft };

/** Optional doc key, version and effective dates, folded away until asked for. */
export function VersioningFields({
  value,
  onChange,
  defaultOpen = false,
}: {
  value: VersionDraft;
  onChange: (patch: Partial<VersionDraft>) => void;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const set = Object.values(value).filter((v) => v.trim()).length;
  return (
    <div className={cx("kb-ver", open && "is-open")}>
      <button
        type="button"
        className="kb-ver__toggle"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
      >
        <Icon name="chevron-right" size={13} />
        Versioning (optional)
        {set > 0 && !open ? <span className="kb-ver__count">{set} set</span> : null}
      </button>
      {open ? (
        <div className="kb-add__grid">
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
        </div>
      ) : null}
    </div>
  );
}

export function AddDocumentPanel({
  busy,
  onAdd,
  defaultMode = "paste",
  accept = acceptFor(null),
  formatCount,
  maxFileBytes,
}: {
  busy: boolean;
  onAdd: (submission: DocSubmission) => Promise<boolean>;
  defaultMode?: AddMode;
  /** The `accept` list for the file input, from the engine's supported extensions. */
  accept?: string;
  formatCount?: number;
  maxFileBytes?: number;
}) {
  const [mode, setMode] = useState<AddMode>(defaultMode);
  const [draft, setDraft] = useState<DocDraft>(EMPTY_DOC_DRAFT);
  const [files, setFiles] = useState<File[]>([]);
  const [dragging, setDragging] = useState(false);
  const [title, setTitle] = useState("");
  const [version, setVersion] = useState<VersionDraft>(EMPTY_VERSION_DRAFT);
  const set = (patch: Partial<DocDraft>) => setDraft((d) => ({ ...d, ...patch }));
  const oversized = maxFileBytes ? files.filter((f) => f.size > maxFileBytes) : [];
  const tooBig = oversized.length > 0;
  const ready = mode === "upload" ? files.length > 0 && !tooBig : documentRequest(draft) !== null;

  const submit = (): Promise<boolean> =>
    mode === "upload" && files.length > 0
      ? onAdd({ kind: "upload", files, title: files.length === 1 ? title : "", version })
      : onAdd({ kind: "paste", draft, version });

  return (
    <form
      className="kb-add"
      aria-label="Add document"
      onSubmit={(event) => {
        event.preventDefault();
        void submit().then((ok) => {
          if (!ok) return;
          setDraft(EMPTY_DOC_DRAFT);
          setFiles([]);
          setTitle("");
          setVersion(EMPTY_VERSION_DRAFT);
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
            { value: "upload", label: "Upload files" },
          ]}
        />
      </div>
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
            <Icon name="doc" size={18} />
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
                  {formatCount ? ` · ${formatCount} formats` : ""}
                  {maxFileBytes ? ` · up to ${formatBytes(maxFileBytes)} each` : ""}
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
        </>
      )}
      <VersioningFields value={version} onChange={(p) => setVersion((v) => ({ ...v, ...p }))} />
      <div className="kb-add__actions">
        <Button type="submit" variant="primary" size="sm" disabled={busy || !ready}>
          {mode === "upload" ? "Upload to knowledge base" : "Add to knowledge base"}
        </Button>
      </div>
    </form>
  );
}
