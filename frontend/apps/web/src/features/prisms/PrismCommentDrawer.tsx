import type { PrismCommentDto } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { type FormEvent, type ReactNode, useState } from "react";
import { CanvasGlyph } from "./canvasGlyphs";
import { initialFrom } from "./prismAccess";
import {
  type CommentThread,
  FIX_BATCH,
  type PendingAnchor,
  anchorSummary,
  groupCommentThreads,
} from "./prismComments";
import "./prismComments.css";

export type FilterKind = "open" | "resolved" | "all";

export interface PrismCommentDrawerProps {
  comments: readonly PrismCommentDto[];
  version: number;
  canResolve: boolean;
  canFixWithAi: boolean;
  /** Comments from another version whose place this one may not have; the AI skips them. */
  needsReview: ReadonlySet<string>;
  currentUserId: string | null;
  activeCommentId: string | null;
  pendingAnchor: PendingAnchor | null;
  commentMode: boolean;
  canPinPreview: boolean;
  busy: boolean;
  onSelectComment: (comment: PrismCommentDto) => void;
  onClearAnchor: () => void;
  onTogglePinMode: () => void;
  onCreate: (body: string, anchor: PendingAnchor | null, parentId?: string) => Promise<boolean>;
  onSetStatus: (commentId: string, status: "open" | "resolved") => Promise<void>;
  onDelete: (commentId: string) => Promise<void>;
  onAskAiFix: (threads: readonly CommentThread[]) => void;
  onClose: () => void;
  /** A Motion Prism reviews by frame: its column replaces the list and the composer. */
  motion?:
    | {
        counts: { open: number; resolved: number; all: number };
        render: (filter: FilterKind) => ReactNode;
      }
    | undefined;
}

/** Collaborative & AI-fix Comments sidebar for Prisms (threads, anchors, single & batch AI fix). */
export function PrismCommentDrawer({
  comments,
  canResolve,
  canFixWithAi,
  needsReview,
  version,
  currentUserId,
  activeCommentId,
  pendingAnchor,
  commentMode,
  canPinPreview,
  busy,
  onSelectComment,
  onClearAnchor,
  onTogglePinMode,
  onCreate,
  onSetStatus,
  onDelete,
  onAskAiFix,
  onClose,
  motion,
}: PrismCommentDrawerProps) {
  const [filter, setFilter] = useState<FilterKind>("open");
  const [draft, setDraft] = useState("");
  const [replyingTo, setReplyingTo] = useState<string | null>(null);
  const [replyDraft, setReplyDraft] = useState("");

  const allThreads = groupCommentThreads(comments);
  const openThreads = allThreads.filter((t) => t.root.status === "open");
  const resolvedThreads = allThreads.filter((t) => t.root.status === "resolved");
  const ready = openThreads.filter((t) => !needsReview.has(t.root.id));
  const unplaced = openThreads.length - ready.length;
  const visible =
    filter === "open" ? openThreads : filter === "resolved" ? resolvedThreads : allThreads;
  const counts = motion?.counts ?? {
    open: openThreads.length,
    resolved: resolvedThreads.length,
    all: allThreads.length,
  };

  const submitNew = async (e: FormEvent) => {
    e.preventDefault();
    const text = draft.trim();
    if (!text) return;
    const ok = await onCreate(text, pendingAnchor);
    if (ok) {
      setDraft("");
      onClearAnchor();
    }
  };

  const submitReply = async (e: FormEvent, parentId: string) => {
    e.preventDefault();
    const text = replyDraft.trim();
    if (!text) return;
    const ok = await onCreate(text, null, parentId);
    if (ok) {
      setReplyDraft("");
      setReplyingTo(null);
    }
  };

  const pendingOn =
    pendingAnchor?.version !== undefined && pendingAnchor.version !== version
      ? ` on v${pendingAnchor.version}`
      : "";
  const pendingLabel = pendingAnchor
    ? anchorSummary(pendingAnchor.kind, pendingAnchor.anchor)
    : null;

  return (
    <aside className="pc-cmt" aria-label="Prism comments">
      <header className="pc-cmt__head">
        <h3 className="pc-cmt__title">Comments</h3>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Close comments"
          icon={<Icon name="x" size={14} />}
          onClick={onClose}
        />
      </header>

      <fieldset className="pc-cmt__filters">
        <legend className="sr-only">Filter comments</legend>
        <button
          type="button"
          className="pc-cmt__tab"
          aria-pressed={filter === "open"}
          onClick={() => setFilter("open")}
        >
          Open ({counts.open})
        </button>
        <button
          type="button"
          className="pc-cmt__tab"
          aria-pressed={filter === "resolved"}
          onClick={() => setFilter("resolved")}
        >
          Resolved ({counts.resolved})
        </button>
        <button
          type="button"
          className="pc-cmt__tab"
          aria-pressed={filter === "all"}
          onClick={() => setFilter("all")}
        >
          All ({counts.all})
        </button>
      </fieldset>

      {motion ? motion.render(filter) : null}

      {!motion && canFixWithAi && canResolve && ready.length > 0 ? (
        <div className="pc-cmt__batch">
          <span className="pc-cmt__batch-copy">
            {ready.length === 1
              ? "1 comment ready for AI"
              : `${ready.length} comments ready for AI`}
            {unplaced > 0 ? `, ${unplaced} to re-pin` : ""}
          </span>
          <Button
            size="sm"
            variant="primary"
            icon={<Icon name="sparkle" size={12} />}
            onClick={() => onAskAiFix(ready.slice(0, FIX_BATCH))}
          >
            {ready.length > FIX_BATCH ? `Fix ${FIX_BATCH}` : "Fix all"} in chat
          </Button>
        </div>
      ) : null}

      {motion ? null : (
        <>
          <div className="pc-cmt__list">
            {visible.length === 0 ? (
              <p className="pc-cmt__empty">
                {filter === "resolved"
                  ? "No resolved comments yet."
                  : "No open comments yet. Pin an element in Preview, click a line in Code, or leave a note below."}
              </p>
            ) : (
              visible.map((thread) => {
                const c = thread.root;
                const summary = anchorSummary(c.anchorKind, c.anchor);
                const isActive = activeCommentId === c.id;
                const isResolved = c.status === "resolved";
                const isGuest = !c.authorUserId;
                const unsure = !isResolved && needsReview.has(c.id);
                const canDelete =
                  canResolve || (currentUserId !== null && c.authorUserId === currentUserId);
                return (
                  <article
                    key={c.id}
                    className={cx(
                      "pc-cmt__card",
                      isActive && "pc-cmt__card--active",
                      isResolved && "pc-cmt__card--resolved",
                    )}
                  >
                    <div className="pc-cmt__meta">
                      <span className="pc-cmt__av" aria-hidden="true">
                        {initialFrom(c.authorLabel)}
                      </span>
                      <span className="pc-cmt__author">{c.authorLabel}</span>
                      {isGuest ? <span className="pc-cmt__pill">Invited</span> : null}
                      <span className="pc-cmt__pill rai-mono">v{c.version}</span>
                      {isResolved && c.resolvedInVersion ? (
                        <span className="pc-cmt__pill rai-mono">Fixed v{c.resolvedInVersion}</span>
                      ) : null}
                    </div>

                    {summary ? (
                      <button
                        type="button"
                        className="pc-cmt__anchor"
                        onClick={() => onSelectComment(c)}
                      >
                        <CanvasGlyph
                          name={c.anchorKind === "code_line" ? "code" : "pin"}
                          size={11}
                        />
                        <span>{summary}</span>
                      </button>
                    ) : null}

                    <p className="pc-cmt__body">{c.body}</p>
                    {unsure ? (
                      <p className="pc-cmt__note">
                        <Icon name="alert" size={12} />
                        <span>
                          Its place in v{version} isn't certain. Pin it again or resolve it.
                        </span>
                      </p>
                    ) : null}

                    <div className="pc-cmt__acts">
                      {canFixWithAi && canResolve && !isResolved && !unsure ? (
                        <button
                          type="button"
                          className="pc-cmt__act pc-cmt__act--ai"
                          onClick={() => onAskAiFix([thread])}
                        >
                          <Icon name="sparkle" size={11} />
                          Ask AI to fix in chat
                        </button>
                      ) : null}
                      <button
                        type="button"
                        className="pc-cmt__act"
                        onClick={() => setReplyingTo(replyingTo === c.id ? null : c.id)}
                      >
                        Reply
                      </button>
                      {canResolve ? (
                        <button
                          type="button"
                          className="pc-cmt__act"
                          disabled={busy}
                          onClick={() => void onSetStatus(c.id, isResolved ? "open" : "resolved")}
                        >
                          {isResolved ? "Reopen" : "Resolve"}
                        </button>
                      ) : null}
                      {canDelete ? (
                        <button
                          type="button"
                          className="pc-cmt__act pc-cmt__act--danger"
                          disabled={busy}
                          onClick={() => void onDelete(c.id)}
                        >
                          Delete
                        </button>
                      ) : null}
                    </div>

                    {thread.replies.length > 0 ? (
                      <div className="pc-cmt__replies">
                        {thread.replies.map((r) => (
                          <div key={r.id} className="pc-cmt__reply">
                            <div className="pc-cmt__meta">
                              <span className="pc-cmt__author">{r.authorLabel}</span>
                              {!r.authorUserId ? (
                                <span className="pc-cmt__pill">Invited</span>
                              ) : null}
                            </div>
                            <p className="pc-cmt__body">{r.body}</p>
                          </div>
                        ))}
                      </div>
                    ) : null}

                    {replyingTo === c.id ? (
                      <form
                        className="pc-cmt__reply-form"
                        onSubmit={(e) => void submitReply(e, c.id)}
                      >
                        <textarea
                          className="pc-cmt__ta"
                          rows={2}
                          placeholder="Write a reply…"
                          aria-label="Reply text"
                          value={replyDraft}
                          onChange={(e) => setReplyDraft(e.target.value)}
                        />
                        <div className="pc-cmt__foot">
                          <button
                            type="button"
                            className="pc-cmt__act"
                            onClick={() => {
                              setReplyingTo(null);
                              setReplyDraft("");
                            }}
                          >
                            Cancel
                          </button>
                          <Button
                            size="sm"
                            variant="primary"
                            type="submit"
                            disabled={busy || !replyDraft.trim()}
                          >
                            Reply
                          </Button>
                        </div>
                      </form>
                    ) : null}
                  </article>
                );
              })
            )}
          </div>

          <form className="pc-cmt__compose" onSubmit={(e) => void submitNew(e)}>
            {pendingLabel ? (
              <div className="pc-cmt__pending">
                <span>
                  Pinned{pendingOn}: {pendingLabel}
                </span>
                <button
                  type="button"
                  className="pc-pick-banner__cancel"
                  aria-label="Clear pinned anchor"
                  onClick={onClearAnchor}
                >
                  ×
                </button>
              </div>
            ) : null}
            <textarea
              className="pc-cmt__ta"
              rows={2}
              placeholder="Add a comment for your team or for AI to fix…"
              aria-label="New comment"
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
            />
            <div className="pc-cmt__foot">
              {canPinPreview ? (
                <button
                  type="button"
                  className={cx("pc-cmt__act", commentMode && "pc-cmt__act--ai")}
                  aria-pressed={commentMode}
                  onClick={onTogglePinMode}
                >
                  <CanvasGlyph name="pin" size={11} />
                  {commentMode ? "Click preview…" : "Pin element"}
                </button>
              ) : (
                <span />
              )}
              <Button size="sm" variant="primary" type="submit" disabled={busy || !draft.trim()}>
                Comment
              </Button>
            </div>
          </form>
        </>
      )}
    </aside>
  );
}
