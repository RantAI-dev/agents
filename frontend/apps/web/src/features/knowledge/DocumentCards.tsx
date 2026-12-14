import type { KbDocumentDto } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { type MouseEvent, useRef } from "react";
import type { RantaiApi } from "../../lib/api";
import { MoreMenu, type MoreMenuItem } from "../agents/MoreMenu";
import "../agents/agentWork.css";
import "../../styles/kbStatus.css";
import {
  documentFacts,
  extensionOf,
  fileIcon,
  fileKind,
  pageSnippet,
  parseDelimited,
} from "./kbFiles";
import { type JobView, jobLabel, jobPercent, versionPill } from "./kbUpload";
import { type CardPreview, useCardPreview } from "./useDocumentPreview";

/** Live ingest progress: a determinate bar when the engine reports progress, a sweep otherwise. */
export function JobProgress({ job }: { job: JobView | undefined }) {
  const pct = job ? jobPercent(job) : null;
  const label = job ? jobLabel(job) : "queued";
  return (
    <output className="kb-job" aria-label={`Indexing: ${label}`}>
      <span className={cx("kb-job__track", pct === null && "is-indeterminate")} aria-hidden="true">
        <i style={pct === null ? undefined : { width: `${pct}%` }} />
      </span>
      <span className="kb-job__label">{label}</span>
    </output>
  );
}

export interface DocumentItemProps {
  doc: KbDocumentDto;
  job?: JobView | undefined;
  busy: boolean;
  canEdit: boolean;
  /** The document's own address, so it can open in a new tab. */
  href?: string | undefined;
  onOpen: (doc: KbDocumentDto) => void;
  onRetry: (doc: KbDocumentDto) => void;
  onDownload: (doc: KbDocumentDto) => void;
  onDelete: (doc: KbDocumentDto) => void;
}

/** A real link where the host has addresses; a plain click stays in the app. */
function OpenTitle({ doc, href, onOpen }: Pick<DocumentItemProps, "doc" | "href" | "onOpen">) {
  if (!href) {
    return (
      <button type="button" className="kb-item__open" onClick={() => onOpen(doc)}>
        {doc.title}
      </button>
    );
  }
  return (
    <a
      className="kb-item__open"
      href={href}
      onClick={(event: MouseEvent) => {
        if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
        event.preventDefault();
        onOpen(doc);
      }}
    >
      {doc.title}
    </a>
  );
}

function itemActions({
  doc,
  busy,
  canEdit,
  onOpen,
  onDownload,
  onDelete,
}: DocumentItemProps): MoreMenuItem[] {
  return [
    { label: "Open", onSelect: () => onOpen(doc) },
    { label: "Download", onSelect: () => onDownload(doc) },
    ...(canEdit
      ? [{ label: "Delete", danger: true, disabled: busy, onSelect: () => onDelete(doc) }]
      : []),
  ];
}

/** Says something only when there is something to say: a ready document has no status line. */
function ItemStatus({ doc, job, busy, canEdit, onRetry }: DocumentItemProps) {
  if (doc.status === "indexing") return <JobProgress job={job} />;
  if (doc.status !== "failed" && !doc.errorMessage) return null;
  const retry = canEdit && doc.status === "failed" && doc.ingestJobId;
  return (
    <div className="kb-item__fail">
      <p className="kb-doc__error" title={doc.errorMessage ?? undefined}>
        {doc.errorMessage || "Indexing failed."}
      </p>
      {retry ? (
        <Button size="sm" variant="secondary" disabled={busy} onClick={() => onRetry(doc)}>
          Retry
        </Button>
      ) : null}
    </div>
  );
}

function ItemFacts({ doc }: { doc: KbDocumentDto }) {
  const version = versionPill(doc.docVersion);
  return (
    <p className="kb-item__facts">
      {documentFacts(doc).join(" · ")}
      {version ? <span className="kb-doc__version rai-mono">{version}</span> : null}
    </p>
  );
}

/** A miniature of the document: the picture, the first rows, or the opening of the page. */
export function PreviewArt({ doc, preview }: { doc: KbDocumentDto; preview: CardPreview }) {
  const kind = fileKind(doc);
  if (preview.kind === "image") {
    return <img className="kb-art__image" src={preview.url} alt="" draggable={false} />;
  }
  if (preview.kind === "text") {
    const ext = extensionOf(doc.filename);
    const rows =
      ext === "csv" || ext === "tsv"
        ? parseDelimited(preview.text, ext === "tsv" ? "\t" : ",", 8)
        : [];
    if (rows.length > 1) {
      return (
        <div className="kb-art__sheet">
          <table>
            <tbody>
              {rows.map((row, r) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: a static miniature, never reordered.
                <tr key={r}>
                  {row.slice(0, 4).map((cell, c) => (
                    // biome-ignore lint/suspicious/noArrayIndexKey: same.
                    <td key={c}>{cell}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      );
    }
    const { heading, body } = pageSnippet(preview.text);
    return (
      <div className="kb-art__page">
        {heading ? <strong>{heading}</strong> : null}
        <span>{body}</span>
      </div>
    );
  }
  return (
    <span className={cx("kb-art__icon", preview.kind === "loading" && "is-loading")}>
      <Icon name={fileIcon(kind)} size={30} />
    </span>
  );
}

function DocumentCard({ api, ...item }: DocumentItemProps & { api: RantaiApi }) {
  const { doc } = item;
  const ref = useRef<HTMLLIElement>(null);
  const preview = useCardPreview(api, doc, ref);
  return (
    <li ref={ref} className="kb-card">
      <div className="kb-art" aria-hidden="true">
        <PreviewArt doc={doc} preview={preview} />
      </div>
      <div className="kb-card__body">
        <div className="kb-card__line">
          <OpenTitle {...item} />
          <MoreMenu label={`Actions for ${doc.title}`} items={itemActions(item)} />
        </div>
        <ItemFacts doc={doc} />
        <ItemStatus {...item} />
      </div>
    </li>
  );
}

function DocumentRow(item: DocumentItemProps) {
  const { doc } = item;
  const kind = fileKind(doc);
  return (
    <li className="kb-row">
      <span className={cx("kb-row__icon", `is-${kind}`)} aria-hidden="true">
        <Icon name={fileIcon(kind)} size={18} />
      </span>
      <div className="kb-row__main">
        <OpenTitle {...item} />
        {doc.filename !== doc.title ? <span className="kb-row__file">{doc.filename}</span> : null}
        <ItemStatus {...item} />
      </div>
      <ItemFacts doc={doc} />
      <MoreMenu label={`Actions for ${doc.title}`} items={itemActions(item)} />
    </li>
  );
}

export interface DocumentCollectionProps extends Omit<DocumentItemProps, "doc" | "job" | "href"> {
  docs: readonly KbDocumentDto[];
  /** Latest job state per document id, from polling. */
  jobs?: Readonly<Record<string, JobView>>;
  hrefFor?: ((doc: KbDocumentDto) => string) | undefined;
}

export function DocumentGrid({
  api,
  docs,
  jobs = {},
  hrefFor,
  ...rest
}: DocumentCollectionProps & { api: RantaiApi }) {
  return (
    <ul className="kb-grid">
      {docs.map((d) => (
        <DocumentCard key={d.id} api={api} doc={d} job={jobs[d.id]} href={hrefFor?.(d)} {...rest} />
      ))}
    </ul>
  );
}

export function DocumentList({ docs, jobs = {}, hrefFor, ...rest }: DocumentCollectionProps) {
  return (
    <ul className="kb-rows">
      {docs.map((d) => (
        <DocumentRow key={d.id} doc={d} job={jobs[d.id]} href={hrefFor?.(d)} {...rest} />
      ))}
    </ul>
  );
}
