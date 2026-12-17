import { Button, Icon, SelectMenu } from "@rantai/ui";
import { type FormEvent, type KeyboardEvent, useEffect, useLayoutEffect, useRef } from "react";
import { rangeLabel } from "./anchor";
import { checkDraft, frameOnlyDraft, hasRange, shotEnd, withRange } from "./composer";
import { formatTime } from "./playback";
import { PAUSED_COPY } from "./switches";
import type { MotionReview } from "./useMotionReview";

const PROBLEM_COPY = {
  reversed: "The end must come after the start.",
  outside: "The range must stay inside the film.",
  reference: "The range must include the pinned frame.",
  target: "That layer isn't visible on this frame. Choose another target or Frame only.",
} as const;

/** Seconds with two decimals for a frame, as the number fields show it. */
const seconds = (frame: number, fps: number) => (frame / fps).toFixed(2);

/** A seconds field that commits on blur or Enter, so typing "2." never jumps the value. */
function SecondsField({
  label,
  frame,
  fps,
  onCommit,
}: {
  label: string;
  frame: number;
  fps: number;
  onCommit: (frame: number) => void;
}) {
  const commit = (raw: string) => {
    const value = Number(raw);
    if (raw.trim() && Number.isFinite(value)) onCommit(Math.round(value * fps));
  };
  return (
    <label className="mr-field">
      <span>{label}</span>
      <input
        key={frame}
        type="number"
        inputMode="decimal"
        step={0.01}
        min={0}
        className="mr-field__input rai-mono"
        defaultValue={seconds(frame, fps)}
        aria-label={`${label} in seconds`}
        onBlur={(e) => commit(e.currentTarget.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter") {
            e.preventDefault();
            commit(e.currentTarget.value);
          }
        }}
      />
      <span className="mr-field__unit">s</span>
    </label>
  );
}

/**
 * The composer beside the film (spec section 4, steps 5–6): time, target, optional range in the
 * same shot and the version it is posted to. Its location is frozen when it opens; moving the
 * playhead afterwards changes nothing until you re-pin.
 */
export function MotionComposer({ review }: { review: MotionReview }) {
  const stored = review.draft;
  const draft = stored?.frameOnly ? frameOnlyDraft(stored) : stored;
  const text = useRef<HTMLTextAreaElement>(null);
  const opener = useRef<Element | null>(null);
  const key = draft?.key;

  useLayoutEffect(() => {
    opener.current = document.activeElement;
    return () => {
      const back = opener.current;
      if (back instanceof HTMLElement && back.isConnected) back.focus({ preventScroll: true });
    };
  }, []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: focuses once per draft
  useEffect(() => {
    text.current?.focus({ preventScroll: true });
  }, [key]);

  if (!draft) return null;
  const scene = review.sceneFor(draft.version);
  const geometry = draft.version === review.version ? review.geometry : null;
  if (!scene) return null;
  const { fps } = scene;
  const check = geometry ? checkDraft(scene, geometry, draft) : null;
  const problem = check && !check.ok ? check.problem : null;
  const sending = review.status.kind === "sending";
  const failed = review.status.kind === "failed" ? review.status : null;
  // Paused mid-draft: the words and frame stay, only posting waits.
  const paused = !review.switches.review;
  const elsewhere = draft.version !== review.version;
  const proofOnly =
    draft.frameOnly ||
    (review.proof !== null &&
      review.proof.version === draft.version &&
      (review.playerUnavailable || review.engine === "failed"));
  const cut = shotEnd(scene, draft.range.reference);
  const ranged = hasRange(draft);
  const time = rangeLabel(draft.range.start, draft.range.endExclusive, fps);
  const frames = draft.range.endExclusive - draft.range.start;

  const submit = (e: FormEvent) => {
    e.preventDefault();
    void review.post();
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      review.onEscape();
    } else if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
      e.preventDefault();
      void review.post();
    }
  };

  return (
    <form
      className="mr-composer"
      aria-label={draft.repin ? "Re-pin comment" : "New comment"}
      onSubmit={submit}
      onKeyDown={onKeyDown}
    >
      <div className="mr-composer__head">
        <h4 className="mr-composer__title">
          {draft.repin ? "Re-pin at " : "Comment at "}
          <span className="rai-mono">{time}</span>
        </h4>
        <span className="mr-ver" title={`Posts to version ${draft.version}`}>
          v{draft.version}
        </span>
        <button
          type="button"
          className="mr-icon"
          aria-label={draft.text.trim() ? "Close and keep draft" : "Close comment"}
          onClick={review.dismiss}
        >
          <Icon name="x" size={14} />
        </button>
      </div>

      {elsewhere ? (
        <output className="mr-composer__moved">
          <p>
            Pinned to v{draft.version} at {formatTime(draft.range.reference, fps)}. You're viewing v
            {review.version}.
          </p>
          <div className="mr-composer__row">
            <button type="button" className="mr-link" onClick={review.postToOriginal}>
              Post to v{draft.version}
            </button>
            <button type="button" className="mr-link" onClick={review.repinHere}>
              Re-pin on v{review.version}
            </button>
          </div>
        </output>
      ) : null}

      {review.relocating ? (
        <p className="mr-composer__hint">Click the film where this note belongs, or pick below.</p>
      ) : null}

      <div className="mr-composer__row">
        <span className="mr-field__label" aria-hidden="true">
          Pin to
        </span>
        <SelectMenu
          ariaLabel="Pin to"
          className="mr-composer__target"
          value={draft.choiceId}
          disabled={elsewhere}
          options={draft.choices.map((c) => ({ value: c.id, label: c.label }))}
          onChange={(choiceId) => review.edit({ choiceId })}
        />
        <label className="mr-check">
          <input
            type="checkbox"
            checked={ranged}
            disabled={elsewhere || proofOnly || cut - draft.range.reference < 2}
            onChange={(e) => review.setRange(withRange(scene, draft, e.target.checked).range)}
          />
          Range
        </label>
      </div>

      {ranged ? (
        <div className="mr-composer__row mr-composer__range">
          <SecondsField
            label="Start"
            frame={draft.range.start}
            fps={fps}
            onCommit={(f) => review.setBounds(f, draft.range.endExclusive)}
          />
          <SecondsField
            label="End"
            frame={draft.range.endExclusive}
            fps={fps}
            onCommit={(f) => review.setBounds(draft.range.start, f)}
          />
          <span className="mr-composer__len rai-mono">
            {seconds(frames, fps)} s · {frames} frames
          </span>
        </div>
      ) : null}

      {problem?.reason === "cross_shot" ? (
        <p className="mr-composer__problem" role="alert">
          <span>This range crosses the cut at {formatTime(problem.cut, fps)}.</span>
          <button
            type="button"
            className="mr-link"
            disabled={sending || !draft.text.trim() || !!draft.repin}
            onClick={() => void review.split()}
          >
            Split into two comments
          </button>
        </p>
      ) : problem && problem.reason !== "empty" ? (
        <p className="mr-composer__problem" role="alert">
          {PROBLEM_COPY[problem.reason]}
        </p>
      ) : null}

      {draft.repin ? null : (
        <textarea
          ref={text}
          className="pc-cmt__ta mr-composer__text"
          rows={3}
          maxLength={4000}
          aria-label="Comment"
          placeholder="What would you change here?"
          value={draft.text}
          onChange={(e) => review.edit({ text: e.target.value })}
        />
      )}
      <p className="mr-composer__help">
        {ranged ? "I and O set the range from the playhead. " : ""}Only this frame is pinned, even
        if the film moves on.
      </p>

      {paused ? (
        <output className="mr-composer__problem">{PAUSED_COPY.review}</output>
      ) : failed ? (
        <p className="mr-composer__problem" role="alert">
          <span>{failed.message}</span>
          {failed.retry ? (
            <button type="button" className="mr-link" onClick={() => void review.post()}>
              Retry
            </button>
          ) : null}
        </p>
      ) : null}

      <div className="mr-composer__actions">
        <Button size="sm" variant="ghost" onClick={review.discard} disabled={sending}>
          Discard
        </Button>
        <Button
          size="sm"
          variant="primary"
          type="submit"
          disabled={
            paused ||
            sending ||
            (problem !== null && !elsewhere) ||
            (elsewhere && !draft.text.trim())
          }
        >
          {sending ? "Posting…" : draft.repin ? "Save pin" : "Post comment"}
        </Button>
      </div>
    </form>
  );
}
