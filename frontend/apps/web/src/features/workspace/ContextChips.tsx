import { Icon, cx } from "@rantai/ui";
import type { ReactNode } from "react";
import { type Attachment, formatBytes } from "./attachments";
import type { DesignPick, PrismPick } from "./chatContext";
import { prismKindLabel } from "./chatContext";
import { Glyph } from "./glyphs";

export interface ContextChipsProps {
  files: readonly Attachment[];
  onRemoveFile: (name: string) => void;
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

/** Removable chips for everything attached to the next turn, above the textarea. */
export function ContextChips(props: ContextChipsProps) {
  const { files, prisms, designSystem, toolCount } = props;
  if (files.length + prisms.length + toolCount === 0 && !designSystem) return null;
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
      {files.map((f) => (
        <Chip
          key={f.name}
          kind="file"
          icon={<Glyph name="paperclip" size={13} />}
          label={f.name}
          meta={formatBytes(f.size)}
          onRemove={() => props.onRemoveFile(f.name)}
        />
      ))}
    </div>
  );
}
