import { useState } from "react";
import type { RecentChat } from "./data";
import { Glyph } from "./glyphs";

export interface RecentRowProps {
  chat: RecentChat;
  active: boolean;
  onOpen?: ((id: string) => void) | undefined;
  /** Hover/focus "Rename"; resolves once the server has the new title. */
  onRename?: ((id: string, title: string) => Promise<void> | void) | undefined;
  /** Hover/focus "Delete", behind an inline confirm. */
  onDelete?: ((id: string) => Promise<void> | void) | undefined;
}

/** Server limit for `PATCH /v1/chats/{id}`. */
export const MAX_TITLE = 200;

/** Trimmed, capped title, or null when the edit should be dropped (blank or unchanged). */
export function renamedTitle(draft: string, current: string): string | null {
  const next = draft.trim().slice(0, MAX_TITLE);
  return next && next !== current ? next : null;
}

type Mode = "idle" | "rename" | "confirm-delete";

export function RecentRow({ chat, active, onOpen, onRename, onDelete }: RecentRowProps) {
  const [mode, setMode] = useState<Mode>("idle");
  const [draft, setDraft] = useState(chat.title);

  const commit = () => {
    const next = renamedTitle(draft, chat.title);
    setMode("idle");
    if (next) void onRename?.(chat.id, next);
  };

  if (mode === "rename") {
    return (
      <li className="side__recent-row is-editing">
        <input
          className="side__recent-input"
          aria-label="Chat title"
          maxLength={MAX_TITLE}
          value={draft}
          // biome-ignore lint/a11y/noAutofocus: the input only appears after the user picks Rename.
          autoFocus
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Enter") commit();
            if (event.key === "Escape") {
              setDraft(chat.title);
              setMode("idle");
            }
          }}
        />
      </li>
    );
  }

  if (mode === "confirm-delete") {
    return (
      <li className="side__recent-row is-confirming">
        <span className="side__recent-confirm">Delete this chat?</span>
        <button
          type="button"
          className="side__recent-act side__recent-act--danger"
          onClick={() => {
            setMode("idle");
            void onDelete?.(chat.id);
          }}
        >
          Delete
        </button>
        <button type="button" className="side__recent-act" onClick={() => setMode("idle")}>
          Cancel
        </button>
      </li>
    );
  }

  return (
    <li className="side__recent-row">
      <button
        type="button"
        className="side__recent"
        aria-current={active ? "page" : undefined}
        onClick={() => onOpen?.(chat.id)}
      >
        <span>{chat.title}</span>
      </button>
      {onRename || onDelete ? (
        <span className="side__recent-tools">
          {onRename ? (
            <button
              type="button"
              className="side__recent-tool"
              aria-label={`Rename ${chat.title}`}
              title="Rename"
              onClick={() => {
                setDraft(chat.title);
                setMode("rename");
              }}
            >
              <Glyph name="pencil" size={13} />
            </button>
          ) : null}
          {onDelete ? (
            <button
              type="button"
              className="side__recent-tool"
              aria-label={`Delete ${chat.title}`}
              title="Delete"
              onClick={() => setMode("confirm-delete")}
            >
              <Glyph name="trash" size={13} />
            </button>
          ) : null}
        </span>
      ) : null}
    </li>
  );
}
