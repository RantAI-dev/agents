import type { KbDocumentDto } from "@rantai/api-client";
import { Badge, Button, Icon, Segmented, cx } from "@rantai/ui";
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
    <ul className="kb-docs">
      {docs.map((d) => {
        const status = statusOf(d.status);
        const version = versionPill(d.docVersion);
        const indexing = d.status === "indexing";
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
              {d.status === "failed" && d.errorMessage ? (
                <p className="kb-doc__error">{d.errorMessage}</p>
              ) : !indexing || d.contentText ? (
                <p className="kb-doc__snippet">{snippetOf(d.contentText)}</p>
              ) : null}
            </div>
            <div className="kb-doc__acts">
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
                onClick={() => onDelete(d)}
              />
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
  | { kind: "upload"; file: UploadSource; title: string; version: VersionDraft };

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
  const [file, setFile] = useState<File | null>(null);
  const [title, setTitle] = useState("");
  const [version, setVersion] = useState<VersionDraft>(EMPTY_VERSION_DRAFT);
  const set = (patch: Partial<DocDraft>) => setDraft((d) => ({ ...d, ...patch }));
  const tooBig = Boolean(file && maxFileBytes && file.size > maxFileBytes);
  const ready = mode === "upload" ? file !== null && !tooBig : documentRequest(draft) !== null;

  const submit = (): Promise<boolean> =>
    mode === "upload" && file
      ? onAdd({ kind: "upload", file, title, version })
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
          setFile(null);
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
            { value: "upload", label: "Upload file" },
          ]}
        />
      </div>
      {mode === "upload" ? (
        <>
          <label className={cx("kb-drop", file && "has-file")}>
            <Icon name="doc" size={18} />
            {file ? (
              <span className="kb-drop__file">
                <span className="kb-drop__name">{file.name}</span>
                <span className="kb-drop__size rai-mono">{formatBytes(file.size)}</span>
              </span>
            ) : (
              <span>
                Choose a file
                <span className="kb-drop__hint">
                  {formatCount ? ` · ${formatCount} formats` : ""}
                  {maxFileBytes ? ` · up to ${formatBytes(maxFileBytes)}` : ""}
                </span>
              </span>
            )}
            <input
              type="file"
              className="sr-only"
              accept={accept}
              onChange={(event) => {
                const next = event.target.files?.[0] ?? null;
                setFile(next);
              }}
            />
          </label>
          {tooBig && maxFileBytes ? (
            <p className="kb-doc__error">
              That file is over the {formatBytes(maxFileBytes)} limit.
            </p>
          ) : null}
          <label className="field">
            <span className="field__label">Title</span>
            <input
              className="field__input"
              value={title}
              placeholder={file ? file.name.replace(/\.[^.]+$/, "") : "Defaults to the filename"}
              onChange={(e) => setTitle(e.target.value)}
            />
          </label>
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
