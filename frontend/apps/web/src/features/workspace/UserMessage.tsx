import { Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import { copyText } from "./MarkdownBody";
import { formatBytes, parseAttachments, withAttachments } from "./attachments";
import { Glyph } from "./glyphs";

export interface UserMessageProps {
  content: string;
  /** Resends an edited prompt as a new turn; hides Edit when absent. */
  onEdit?: ((text: string) => void) | undefined;
}

/** A sent prompt: attached files as cards above the text, with Copy and Edit on hover. */
export function UserMessage({ content, onEdit }: UserMessageProps) {
  const { files, prompt } = parseAttachments(content);
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState(prompt);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);

  const resend = () => {
    const text = draft.trim();
    if (!text && files.length === 0) return;
    const kept = files.map((f) => ({ name: f.name, size: f.size, text: f.text }));
    onEdit?.(withAttachments(text, kept));
    setEditing(false);
  };

  return (
    <div className="msg__stack">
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
      {editing ? null : (
        <div className="msg__actions msg__actions--user">
          <button
            type="button"
            className="msg__action"
            aria-label={copied ? "Copied" : "Copy prompt"}
            onClick={() => void copyText(prompt || content).then(setCopied)}
          >
            <Icon name={copied ? "check" : "copy"} size={14} />
            <span>{copied ? "Copied" : "Copy"}</span>
          </button>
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
