import type { ChatAttachmentDto } from "@rantai/api-client";
import { Icon, cx } from "@rantai/ui";
import { type RefObject, useEffect, useRef } from "react";
import { TypeTile } from "./AttachmentTile";
import { fileBadge, formatBytes, hasPages } from "./attachments";
import "./msgAttachments.css";

/** Resolves an attachment to a fetchable URL (the API's `baseUrl` + its content path). */
export type FileUrl = (attachment: ChatAttachmentDto) => string;

export const defaultFileUrl: FileUrl = (a) => a.contentUrl;

function pages(n: number): string {
  return `${n} ${n === 1 ? "page" : "pages"}`;
}

/** `PDF · 1.2 MB · 12 pages` for a document card. */
export function attachmentMeta(a: ChatAttachmentDto): string {
  const parts = [fileBadge(a.filename, a.kind), formatBytes(a.byteSize)];
  if (hasPages(a.kind) && a.pageCount > 0) parts.push(pages(a.pageCount));
  return parts.join(" · ");
}

export interface AttachmentStripProps {
  attachments: readonly ChatAttachmentDto[];
  fileUrl: FileUrl;
  onOpenImage: (id: string) => void;
}

/** A sent turn's files: images as a thumbnail strip, documents as cards that open the original. */
export function AttachmentStrip({ attachments, fileUrl, onOpenImage }: AttachmentStripProps) {
  const images = attachments.filter((a) => a.kind === "image");
  const docs = attachments.filter((a) => a.kind !== "image");
  return (
    <div className="msg-atts">
      {images.length > 0 ? (
        <ul
          className={cx("msg-atts__images", images.length === 1 && "is-single")}
          aria-label="Attached images"
        >
          {images.map((a) => (
            <li key={a.id}>
              <button
                type="button"
                className="msg-img"
                aria-label={`Open image ${a.filename}`}
                onClick={() => onOpenImage(a.id)}
              >
                <img src={fileUrl(a)} alt={a.filename} loading="lazy" decoding="async" />
              </button>
            </li>
          ))}
        </ul>
      ) : null}
      {docs.length > 0 ? (
        <ul className="msg-atts__docs" aria-label="Attached files">
          {docs.map((a) => (
            <li key={a.id}>
              <a
                className="msg-doc"
                href={fileUrl(a)}
                target="_blank"
                rel="noopener noreferrer"
                title={`Open ${a.filename}`}
              >
                <TypeTile name={a.filename} kind={a.kind} />
                <span className="msg-doc__text">
                  <span className="msg-doc__head">
                    <span className="msg-doc__name">{a.filename}</span>
                    {(a.visualPageCount ?? 0) > 0 ? (
                      <span
                        className="msg-doc__vision"
                        title="Scanned pages sent to the vision model"
                      >
                        Vision · {pages(a.visualPageCount ?? 0)}
                      </span>
                    ) : null}
                  </span>
                  <span className="msg-doc__meta">{attachmentMeta(a)}</span>
                </span>
              </a>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

export interface LightboxViewProps {
  image: ChatAttachmentDto;
  src: string;
  onClose: () => void;
  dialogRef?: RefObject<HTMLDialogElement | null>;
}

/** The lightbox markup, free of hooks so its close paths can be exercised without a DOM. */
export function LightboxView({ image, src, onClose, dialogRef }: LightboxViewProps) {
  return (
    <dialog
      ref={dialogRef}
      tabIndex={-1}
      className="lightbox"
      aria-label={image.filename}
      onCancel={(event) => {
        // Escape is handled in onKeyDown so React decides when the dialog unmounts.
        event.preventDefault();
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") onClose();
      }}
      onClick={(event) => {
        // The dialog fills the viewport; a click that lands on it, not the figure, is backdrop.
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <figure className="lightbox__figure">
        <img className="lightbox__img" src={src} alt={image.filename} />
        <figcaption className="lightbox__bar">
          <span className="lightbox__text">
            <span className="lightbox__name">{image.filename}</span>
            <span className="lightbox__meta">
              {fileBadge(image.filename, image.kind)} · {formatBytes(image.byteSize)}
            </span>
          </span>
          <a className="lightbox__open" href={src} target="_blank" rel="noopener noreferrer">
            <Icon name="external" size={13} />
            Open original
          </a>
          <button
            type="button"
            className="lightbox__close"
            aria-label="Close image"
            onClick={onClose}
          >
            <Icon name="x" size={16} />
          </button>
        </figcaption>
      </figure>
    </dialog>
  );
}

/** Full-size image over a frosted backdrop: Escape, a backdrop click or × closes it. */
export function ImageLightbox(props: Omit<LightboxViewProps, "dialogRef">) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    if (!dialog || dialog.open) return;
    if (typeof dialog.showModal === "function") dialog.showModal();
    else dialog.setAttribute("open", "");
    dialog.focus({ preventScroll: true });
    return () => dialog.close();
  }, []);
  return <LightboxView {...props} dialogRef={ref} />;
}
