import { cx } from "@rantai/ui";
import { type AttachmentKind, extensionOf, fileBadge } from "./attachments";
import "./attachTiles.css";

export type FileTone = "pdf" | "docx" | "xlsx" | "pptx" | "image" | "text";

/** Colour family for a file: PDF red, Word sky, Excel green, PowerPoint amber, the rest accent. */
export function fileTone(name: string, kind: AttachmentKind | string): FileTone {
  if (kind === "pdf") return "pdf";
  if (kind === "image") return "image";
  const ext = extensionOf(name);
  if (kind === "document" && (ext === "docx" || ext === "xlsx" || ext === "pptx")) return ext;
  return "text";
}

/** The small page-shaped tile that names a file's type: `PDF`, `DOCX`, `CSV`. */
export function TypeTile({
  name,
  kind,
  className,
}: {
  name: string;
  kind: AttachmentKind | string;
  className?: string;
}) {
  return (
    <span className={cx("att-type", className)} data-tone={fileTone(name, kind)} aria-hidden="true">
      {fileBadge(name, kind)}
    </span>
  );
}
