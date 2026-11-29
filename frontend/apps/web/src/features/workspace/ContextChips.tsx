import { Icon, cx } from "@rantai/ui";
import type { ReactNode } from "react";
import { TypeTile, fileTone } from "./AttachmentTile";
import { type StagedFile, fileBadge, formatBytes, pageMeta } from "./attachments";
import type { DesignPick, PrismPick } from "./chatContext";
import { prismKindLabel } from "./chatContext";

export interface ContextChipsProps {
  files: readonly StagedFile[];
  /** Removes by local staged id. */
  onRemoveFile: (id: string) => void;
  prisms: readonly PrismPick[];
  onRemovePrism: (id: string) => void;
  designSystem: DesignPick | null;
  onClearDesignSystem: () => void;
  toolCount: number;
  onClearTools: () => void;
}

function Chip({
  kind,
  icon,
  label,
  meta,
  onRemove,
}: {
  kind: string;
  icon: ReactNode;
  label: string;
  meta?: string;
  onRemove: () => void;
}) {
  return (
    <span className={cx("file-chip", `file-chip--${kind}`)}>
      {icon}
      <span className="file-chip__name">{label}</span>
      {meta ? <span className="file-chip__size">{meta}</span> : null}
      <button
        type="button"
        className="ctx-kb-chip__x"
        aria-label={`Remove ${label}`}
        onClick={onRemove}
      >
        <Icon name="x" size={10} />
      </button>
    </span>
  );
}

function RemoveFile({ file, onRemove }: { file: StagedFile; onRemove: () => void }) {
  return (
    <button
      type="button"
      className="att-x"
      aria-label={`Remove ${file.name}`}
      title="Remove"
      onClick={onRemove}
    >
      <Icon name="x" size={10} />
    </button>
  );
}

/** An image as a rounded thumbnail; a spinner veils it until the upload lands. */
function ImageChip({ file, onRemove }: { file: StagedFile; onRemove: () => void }) {
  const src = file.previewUrl ?? file.uploaded?.contentUrl;
  return (
    <li
      className={cx("att-thumb", `is-${file.status}`)}
      aria-busy={file.status === "uploading"}
      title={file.status === "error" ? (file.error ?? file.name) : file.name}
    >
      {src ? (
        <img src={src} alt={file.name} />
      ) : (
        <TypeTile name={file.name} kind="image" className="att-thumb__type" />
      )}
      {file.status === "uploading" ? <span className="att-spin" aria-label="Uploading" /> : null}
      {file.status === "error" ? (
        <span className="att-thumb__err" aria-label={file.error ?? "Upload failed"}>
          !
        </span>
      ) : null}
      <RemoveFile file={file} onRemove={onRemove} />
    </li>
  );
}

/** PDFs, Office documents and text as a compact card: type tile, name, size and pages. */
function FileCard({ file, onRemove }: { file: StagedFile; onRemove: () => void }) {
  const pages = file.uploaded ? pageMeta(file.uploaded) : "";
  const meta =
    file.status === "uploading"
      ? "Uploading…"
      : file.status === "error"
        ? (file.error ?? "Upload failed")
        : [formatBytes(file.size), pages].filter(Boolean).join(" · ");
  return (
    <li
      className={cx("att-card", `is-${file.status}`)}
      data-tone={fileTone(file.name, file.kind)}
      aria-busy={file.status === "uploading"}
    >
      <TypeTile name={file.name} kind={file.kind} />
      <span className="att-card__text">
        <span className="att-card__name" title={file.name}>
          {file.name}
        </span>
        <span className="att-card__meta">
          <span className="sr-only">{fileBadge(file.name, file.kind)} · </span>
          {meta}
        </span>
      </span>
      <RemoveFile file={file} onRemove={onRemove} />
    </li>
  );
}

/** Staged files above the chips: image thumbnails first, then document cards. */
function FilePreviews({
  files,
  onRemove,
}: { files: readonly StagedFile[]; onRemove: (id: string) => void }) {
  if (files.length === 0) return null;
  const images = files.filter((f) => f.kind === "image");
  const docs = files.filter((f) => f.kind !== "image");
  return (
    <ul className="composer__attachments" aria-label="Attached files">
      {images.map((f) => (
        <ImageChip key={f.id} file={f} onRemove={() => onRemove(f.id)} />
      ))}
      {docs.map((f) => (
        <FileCard key={f.id} file={f} onRemove={() => onRemove(f.id)} />
      ))}
    </ul>
  );
}

/** Removable previews and chips for everything attached to the next turn, above the textarea. */
export function ContextChips(props: ContextChipsProps) {
  const { files, prisms, designSystem, toolCount } = props;
  if (files.length + prisms.length + toolCount === 0 && !designSystem) return null;
  const hasChips = prisms.length + toolCount > 0 || designSystem !== null;
  return (
    <>
      <FilePreviews files={files} onRemove={props.onRemoveFile} />
      {hasChips ? <Chips {...props} /> : null}
    </>
  );
}

function Chips(props: ContextChipsProps) {
  const { prisms, designSystem, toolCount } = props;
  return (
    <div className="composer__files">
      {designSystem ? (
        <Chip
          kind="design"
          icon={<Icon name="palette" size={13} />}
          label={designSystem.name}
          meta="Design"
          onRemove={props.onClearDesignSystem}
        />
      ) : null}
      {toolCount > 0 ? (
        <Chip
          kind="tools"
          icon={<Icon name="plug" size={13} />}
          label={`${toolCount} ${toolCount === 1 ? "tool" : "tools"}`}
          onRemove={props.onClearTools}
        />
      ) : null}
      {prisms.map((p) => (
        <Chip
          key={p.id}
          kind="prism"
          icon={<Icon name="prism" size={13} />}
          label={p.title || "Untitled"}
          meta={prismKindLabel(p.kind)}
          onRemove={() => props.onRemovePrism(p.id)}
        />
      ))}
    </div>
  );
}
