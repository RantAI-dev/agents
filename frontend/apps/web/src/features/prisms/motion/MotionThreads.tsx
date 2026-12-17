import { Button, Icon, cx } from "@rantai/ui";
import { type FormEvent, useEffect, useRef } from "react";
import { initialFrom } from "../prismAccess";
import { MAPPING_LABELS } from "./anchor";
import { type MotionThreadView, type ThreadFilter, filterThreads } from "./reviewModel";
import { PAUSED_COPY } from "./switches";
import type { MotionReview } from "./useMotionReview";

/** Motion threads: time, target, version and placement, replies, resolve and re-pin. */
export function MotionThreads({ review, filter }: { review: MotionReview; filter: ThreadFilter }) {
  const visible = filterThreads(review.views, filter);
  const replyButtons = useRef(new Map<string, HTMLButtonElement>());
  const replyBox = useRef<HTMLTextAreaElement>(null);
  const replyTo = review.replyTo;
  const lastReply = useRef<string | null>(null);

  useEffect(() => {
    if (replyTo) {
      lastReply.current = replyTo;
      replyBox.current?.focus({ preventScroll: true });
    } else if (lastReply.current) {
      // Focus goes back to the Reply button that opened the form.
      replyButtons.current.get(lastReply.current)?.focus({ preventScroll: true });
      lastReply.current = null;
    }
  }, [replyTo]);

  const quiet = filter === "resolved" ? "No resolved comments yet." : "No comments here yet.";
  return (
    <div className="mr-threads">
      {filter !== "resolved"
        ? review.pending.map((p) => (
            <article key={p.key} className="mr-thread mr-thread--pending" aria-busy="true">
              <div className="mr-thread__meta">
                <span className="mr-thread__author">You</span>
                <span className="mr-tc rai-mono">{p.time}</span>
                <span className="mr-grow" />
                <span className="mr-thread__state">Posting…</span>
              </div>
              <p className="mr-thread__target">{p.target}</p>
              <p className="mr-thread__body">{p.body}</p>
            </article>
          ))
        : null}
      {visible.length === 0 && (filter === "resolved" || review.pending.length === 0) ? (
        <p className="mr-empty">
          {filter === "open" ? "No open comments. Click the film to start a thread." : quiet}
        </p>
      ) : null}
      {visible.map((view) => (
        <Thread
          key={view.root.id}
          view={view}
          review={review}
          replyBox={review.replyTo === view.root.id ? replyBox : null}
          bindReply={(el) => {
            if (el) replyButtons.current.set(view.root.id, el);
            else replyButtons.current.delete(view.root.id);
          }}
        />
      ))}
    </div>
  );
}

/** The explicit choice of this thread for the agent (spec §6); never checked by default. */
function PickBox({ view, review }: { view: MotionThreadView; review: MotionReview }) {
  const { revise } = review;
  if (!revise.available || revise.stage !== "select" || view.root.status !== "open") return null;
  if (!review.switches.proposals) return null;
  const id = view.root.id;
  const checked = revise.chosen.includes(id);
  const block = checked ? null : revise.blockOf(id);
  return (
    <label className="mr-pick" title={block ?? "Include in the agent request"}>
      <input
        type="checkbox"
        checked={checked}
        disabled={block !== null}
        onChange={() => revise.toggle(id)}
      />
      <span className="sr-only">
        {`Include ${view.root.authorLabel}'s note${view.time ? ` at ${view.time}` : ""} in the agent request`}
        {block ? `. ${block}.` : ""}
      </span>
    </label>
  );
}

function Thread({
  view,
  review,
  replyBox,
  bindReply,
}: {
  view: MotionThreadView;
  review: MotionReview;
  replyBox: React.RefObject<HTMLTextAreaElement | null> | null;
  bindReply: (el: HTMLButtonElement | null) => void;
}) {
  const { root, thread, placement } = view;
  const id = root.id;
  const resolved = root.status === "resolved";
  const open = review.expanded.has(id);
  const active = review.activeId === id;
  const replies = thread.replies;
  const placed = placement.anchor;
  const ranged = placed ? placed.endFrameExclusive > placed.startFrame + 1 : false;
  const shot = (placed ?? view.original)?.sceneId;
  const shotName = review.scene?.scenes.find((s) => s.id === shot)?.name ?? shot;
  const reviewNeeded = placement.state === "needs_review" && !resolved;
  const replying = review.replyTo === id;
  const reply = review.replyDraft(id);
  const sending = review.replyStatus.kind === "sending";
  const failed = replying && review.replyStatus.kind === "failed" ? review.replyStatus : null;
  const paused = !review.switches.review;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    void review.postReply(id);
  };

  return (
    <article
      className={cx("mr-thread", active && "mr-thread--active", resolved && "mr-thread--resolved")}
      aria-label={`Comment by ${root.authorLabel}${view.time ? ` at ${view.time}` : ""}`}
    >
      <div className="mr-thread__meta">
        <span className="pc-cmt__av" aria-hidden="true">
          {initialFrom(root.authorLabel)}
        </span>
        <span className="mr-thread__author">{root.authorLabel}</span>
        {view.fresh ? <span className="mr-dot" role="img" aria-label="New activity" /> : null}
        {view.time ? (
          <button
            type="button"
            className="mr-tc rai-mono"
            title="Go to this frame"
            aria-label={`Go to ${view.time}`}
            disabled={!placed && view.originalUnavailable}
            onClick={() => review.select(id)}
          >
            {view.time}
          </button>
        ) : null}
        <span className="mr-grow" />
        <span className="mr-ver" title={`Posted on version ${root.version}`}>
          v{root.version}
        </span>
        <PickBox view={view} review={review} />
      </div>

      <p className="mr-thread__target">
        {view.index > 0 ? (
          <span className="mr-badge" aria-hidden="true">
            {view.index}
          </span>
        ) : null}
        <span>
          {[view.target, shotName].filter(Boolean).join(" · ")}
          {placement.state !== "exact" && !reviewNeeded
            ? ` · ${MAPPING_LABELS[placement.state]}`
            : ""}
          {resolved && root.resolvedInVersion ? ` · Resolved in v${root.resolvedInVersion}` : ""}
        </span>
      </p>
      <p className="mr-thread__body">{root.body}</p>

      {reviewNeeded ? (
        <div className="mr-thread__review">
          <p className="mr-thread__note">
            <Icon name="alert" size={12} />
            <span>
              {view.originalUnavailable
                ? "Original frame unavailable."
                : `Not placed on v${review.version} yet.`}
            </span>
          </p>
          <div className="mr-thread__tools">
            {!view.originalUnavailable && root.version !== review.version ? (
              <button type="button" className="mr-link" onClick={() => review.select(id)}>
                Open on v{root.version}
              </button>
            ) : null}
            {review.canEdit && review.geometry && review.switches.review ? (
              <button type="button" className="mr-link" onClick={() => review.startRepin(id)}>
                Re-pin on this version
              </button>
            ) : null}
          </div>
        </div>
      ) : null}

      {open && replies.length > 0 ? (
        <ul className="mr-replies" aria-label={`Replies to ${root.authorLabel}`}>
          {replies.map((r) => (
            <li key={r.id}>
              <span className="mr-thread__author">{r.authorLabel}</span>
              <p className="mr-thread__body">{r.body}</p>
            </li>
          ))}
        </ul>
      ) : null}

      <div className="mr-thread__tools">
        {replies.length > 0 ? (
          <button
            type="button"
            className="mr-link"
            aria-expanded={open}
            onClick={() => review.toggleReplies(id)}
          >
            {open ? "Hide replies" : replies.length === 1 ? "1 reply" : `${replies.length} replies`}
          </button>
        ) : null}
        <button
          ref={bindReply}
          type="button"
          className="mr-link"
          aria-expanded={replying}
          disabled={paused && !replying}
          onClick={() => review.openReply(replying ? null : id)}
        >
          Reply
        </button>
        {ranged ? (
          <button
            type="button"
            className="mr-tool"
            aria-label={`Loop ${view.time}`}
            onClick={() => review.playRange(id)}
          >
            Range
          </button>
        ) : null}
        <span className="mr-grow" />
        {review.canEdit ? (
          <button
            type="button"
            className="mr-tool"
            onClick={() => void review.setStatusOf(id, resolved ? "open" : "resolved")}
          >
            {resolved ? "Reopen" : "Resolve"}
          </button>
        ) : null}
      </div>

      {replying ? (
        <form
          className="mr-reply"
          onSubmit={submit}
          onKeyDown={(e) => {
            if (e.key === "Escape" && !reply.text.trim()) {
              e.stopPropagation();
              review.openReply(null);
            }
          }}
        >
          <textarea
            ref={replyBox}
            className="pc-cmt__ta"
            rows={2}
            maxLength={4000}
            aria-label={`Reply to ${root.authorLabel}`}
            placeholder="Write a reply…"
            value={reply.text}
            onChange={(e) => review.editReply(id, e.target.value)}
          />
          {paused ? (
            <output className="mr-composer__problem">{PAUSED_COPY.review}</output>
          ) : failed ? (
            <p className="mr-composer__problem" role="alert">
              <span>{failed.message}</span>
              {failed.retry ? (
                <button type="button" className="mr-link" onClick={() => void review.postReply(id)}>
                  Retry
                </button>
              ) : null}
            </p>
          ) : null}
          <div className="mr-composer__actions">
            <Button size="sm" variant="ghost" onClick={() => review.openReply(null)}>
              Cancel
            </Button>
            <Button
              size="sm"
              variant="primary"
              type="submit"
              disabled={sending || !reply.text.trim() || paused}
            >
              {sending ? "Posting…" : "Post reply"}
            </Button>
          </div>
        </form>
      ) : null}
    </article>
  );
}
