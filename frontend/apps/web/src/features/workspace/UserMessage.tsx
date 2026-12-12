import type { ChatAttachmentDto } from "@rantai/api-client";
import { Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import { copyText } from "./MarkdownBody";
import { AttachmentStrip, type FileUrl, ImageLightbox, defaultFileUrl } from "./MessageAttachments";
import { type ParsedFile, formatBytes, parseAttachments, withAttachments } from "./attachments";
import { Glyph } from "./glyphs";

export interface UserMessageProps {
  content: string;
  /** Uploaded files; when empty, legacy inline-fenced files are parsed out of `content`. */
  attachments?: readonly ChatAttachmentDto[] | undefined;
  /** Resolves attachment URLs against the API base; defaults to the DTO's `contentUrl`. */
  fileUrl?: FileUrl | undefined;
  /** Resends an edited prompt (with the same uploaded files) as a new turn; hides Edit when absent. */
  onEdit?: ((text: string, attachments?: readonly ChatAttachmentDto[]) => void) | undefined;
  /** Opens the lightbox on this image id at first render: tests and screenshots. */
  defaultImageId?: string | null;
  /** The person stopped this turn before an answer began. */
  stopped?: boolean | undefined;
}

/**
 * What an edited prompt resends: uploaded files ride along as attachments; legacy fenced files
 * are folded back into the text. Null when there is nothing left to send.
 */
export function editedTurn(
  draft: string,
  attachments: readonly ChatAttachmentDto[],
  legacy: readonly ParsedFile[],
): { text: string; attachments?: readonly ChatAttachmentDto[] } | null {
  const text = draft.trim();
  if (attachments.length > 0) return { text, attachments };
  if (!text && legacy.length === 0) return null;
  return {
    text: withAttachments(
      text,
      legacy.map((f) => ({ name: f.name, size: f.size, text: f.text })),
    ),
  };
}

/** A sent prompt: attached files as cards above the text, with Copy and Edit on hover. */
export function UserMessage({
  content,
  attachments = [],
  fileUrl = defaultFileUrl,
  onEdit,
  defaultImageId = null,
  stopped = false,
}: UserMessageProps) {
  const structured = attachments.length > 0;
  // Structured turns send clean text; only legacy turns carry fenced files in `content`.
  const { files, prompt } = structured ? { files: [], prompt: content } : parseAttachments(content);
  const [viewing, setViewing] = useState<string | null>(defaultImageId);
  const image = attachments.find((a) => a.id === viewing && a.kind === "image") ?? null;
  // A legacy files-only turn copies its raw content; an uploads-only turn has nothing to copy.
  const copyable = prompt || (structured ? "" : content);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(prompt);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);

  const resend = () => {
    const turn = editedTurn(draft, attachments, files);
    if (!turn) return;
    if (turn.attachments) onEdit?.(turn.text, turn.attachments);
    else onEdit?.(turn.text);
    setEditing(false);
  };

  return (
    <div className="msg__stack">
      {structured ? (
        <AttachmentStrip attachments={attachments} fileUrl={fileUrl} onOpenImage={setViewing} />
      ) : null}
      {image ? (
        <ImageLightbox image={image} src={fileUrl(image)} onClose={() => setViewing(null)} />
      ) : null}
      {files.length > 0 ? (
        <ul className="msg__files" aria-label="Attached files">
          {files.map((f, i) => (
            <li key={`${f.name}-${i}`} className="msg-file">
              <span className="msg-file__tile" aria-hidden="true">
                <Icon name="doc" size={14} />
              </span>
              <span className="msg-file__text">
                <span className="msg-file__name">{f.name}</span>
                <span className="msg-file__meta">
                  {(f.lang || "text").toUpperCase()} · {formatBytes(f.size)}
                </span>
              </span>
            </li>
          ))}
        </ul>
      ) : null}
      {editing ? (
        <div className="msg__edit">
          <textarea
            className="msg__edit-input"
            aria-label="Edit message"
            value={draft}
            rows={3}
            // biome-ignore lint/a11y/noAutofocus: the user just asked to edit this message.
            autoFocus
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Enter" && !event.shiftKey) {
                event.preventDefault();
                resend();
              }
              if (event.key === "Escape") setEditing(false);
            }}
          />
          <div className="msg__edit-bar">
            <button type="button" className="msg__action" onClick={() => setEditing(false)}>
              Cancel
            </button>
            <button type="button" className="msg__edit-send" onClick={resend}>
              Send
            </button>
          </div>
        </div>
      ) : prompt ? (
        <div className="msg__body">{prompt}</div>
      ) : null}
      {stopped && !editing ? <span className="msg__stopped">Stopped</span> : null}
      {editing ? null : (
        <div className="msg__actions msg__actions--user">
          {copyable ? (
            <button
              type="button"
              className="msg__action"
              aria-label={copied ? "Copied" : "Copy prompt"}
              onClick={() => void copyText(copyable).then(setCopied)}
            >
              <Icon name={copied ? "check" : "copy"} size={14} />
              <span>{copied ? "Copied" : "Copy"}</span>
            </button>
          ) : null}
          {onEdit ? (
            <button
              type="button"
              className="msg__action"
              aria-label="Edit prompt"
              onClick={() => {
                setDraft(prompt);
                setEditing(true);
              }}
            >
              <Glyph name="pencil" size={14} />
              <span>Edit</span>
            </button>
          ) : null}
        </div>
      )}
    </div>
  );
}
