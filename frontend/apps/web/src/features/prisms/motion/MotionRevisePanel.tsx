import type { MotionProposalOutcomeDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import type { ReactNode } from "react";
import "./motionRevise.css";
import {
  type Approvals,
  ENDED_COPY,
  MAX_THREADS,
  OUTCOME_LABELS,
  PROGRESS_COPY,
  changeViews,
  durationDelta,
  endedOutcomes,
} from "./reviseModel";
import type { MotionRevise, ReviseProblem } from "./reviseStore";
import { PAUSED_COPY } from "./switches";
import type { MotionReview } from "./useMotionReview";

const MAX_INSTRUCTION = 2000;

/** Under the threads: how many notes are picked and the way into the request. */
export function MotionReviseBar({ review }: { review: MotionReview }) {
  const { revise } = review;
  const count = revise.chosen.length;
  if (!review.switches.proposals) {
    return <output className="mr-revise-bar mr-revise-bar--paused">{PAUSED_COPY.proposals}</output>;
  }
  return (
    <div className="mr-revise-bar">
      <span className="mr-revise-bar__count" aria-live="polite">
        {count === 0
          ? "Select notes for the agent"
          : count === 1
            ? "1 note selected"
            : `${count} notes selected`}
      </span>
      <span className="mr-grow" />
      {count > 0 ? (
        <Button size="sm" variant="ghost" onClick={revise.clear}>
          Clear
        </Button>
      ) : null}
      <Button size="sm" variant="primary" disabled={count === 0} onClick={revise.review}>
        Preview edits
      </Button>
      <p className="mr-revise-bar__help">
        {`The agent drafts edits for up to ${MAX_THREADS} open notes. Nothing changes until you accept.`}
      </p>
    </div>
  );
}

/** The request, its progress, and what came back, in place of the threads. */
export function MotionRevisePanel({ review }: { review: MotionReview }) {
  const { revise } = review;
  switch (revise.stage) {
    case "confirm":
    case "sending":
      return <Confirm review={review} />;
    case "working":
      return <Working revise={revise} />;
    case "ready":
    case "accepting":
      return <Result review={review} />;
    case "ended":
      return <Ended review={review} />;
    default:
      return null;
  }
}

function Section({ children, label }: { children: ReactNode; label: string }) {
  return (
    <section className="mr-revise" aria-label={label}>
      {children}
    </section>
  );
}

const APPROVAL_COPY: { key: keyof Approvals; label: string; hint: string }[] = [
  {
    key: "duration",
    label: "Change shot lengths",
    hint: "Later shots move; the film's length may change.",
  },
  {
    key: "assets",
    label: "Swap approved images",
    hint: "Only for images already approved for this film.",
  },
  { key: "parent", label: "Regroup layers", hint: "Moves layers in or out of groups." },
];

function Confirm({ review }: { review: MotionReview }) {
  const { revise } = review;
  const sending = revise.stage === "sending";
  const notes = revise.chosen
    .map((id) => review.views.find((v) => v.root.id === id))
    .filter((v) => v !== undefined);
  const allowed = APPROVAL_COPY.filter((a) => revise.approvals[a.key]).map((a) =>
    a.label.toLowerCase(),
  );
  const touches =
    revise.scope === "film"
      ? "Anything in the film the notes need"
      : "Only the pinned layer and its shot";
  return (
    <Section label="Ask the agent">
      <form
        className="mr-revise__body"
        onSubmit={(e) => {
          e.preventDefault();
          void revise.submit();
        }}
      >
        <header>
          <h3 className="mr-revise__title">
            {revise.inChat ? "Preview edits in chat" : "Ask the agent to preview edits"}
          </h3>
          <p className="mr-revise__lede">
            {`From v${review.version}. You'll compare the result before anything is saved.`}
          </p>
        </header>

        <div>
          <p className="mr-revise__label">
            {notes.length === 1 ? "1 note" : `${notes.length} notes`}
          </p>
          <ul className="mr-revise__list">
            {notes.map((v) => (
              <li key={v.root.id}>
                <div className="mr-revise__item">
                  <p className="mr-revise__meta">
                    {[v.root.authorLabel, v.time, v.target].filter(Boolean).join(" · ")}
                  </p>
                  <p className="mr-revise__text">{v.root.body}</p>
                  {v.thread.replies.length > 0 ? (
                    <ul className="mr-revise__replies" aria-label="Replies sent with it">
                      {v.thread.replies.map((r) => (
                        <li key={r.id}>
                          <span className="mr-revise__meta">{r.authorLabel}</span>
                          <p className="mr-revise__text">{r.body}</p>
                        </li>
                      ))}
                    </ul>
                  ) : null}
                </div>
              </li>
            ))}
          </ul>
        </div>

        <fieldset disabled={sending}>
          <legend className="mr-revise__label">What it may change</legend>
          <label className="mr-choice">
            <input
              type="radio"
              name="mr-scope"
              checked={revise.scope === "target_in_scene"}
              onChange={() => revise.setScope("target_in_scene")}
            />
            <span>
              The pinned layers
              <small>Only what each note points at, in its own shot.</small>
            </span>
          </label>
          <label className="mr-choice">
            <input
              type="radio"
              name="mr-scope"
              checked={revise.scope === "film"}
              onChange={() => revise.setScope("film")}
            />
            <span>
              The whole film
              <small>For notes about pacing, color or anything across shots.</small>
            </span>
          </label>
        </fieldset>

        <fieldset disabled={sending}>
          <legend className="mr-revise__label">Also allow</legend>
          {APPROVAL_COPY.map((a) => (
            <label key={a.key} className="mr-choice">
              <input
                type="checkbox"
                checked={revise.approvals[a.key]}
                onChange={(e) => revise.setApproval(a.key, e.currentTarget.checked)}
              />
              <span>
                {a.label}
                <small>{a.hint}</small>
              </span>
            </label>
          ))}
        </fieldset>

        <label className="mi-field">
          <span>Instruction (optional)</span>
          <textarea
            className="mi-input"
            maxLength={MAX_INSTRUCTION}
            disabled={sending}
            placeholder="e.g. Keep the brand color; only fix the timing."
            value={revise.instruction}
            onChange={(e) => revise.setInstruction(e.currentTarget.value)}
          />
        </label>

        <p className="mr-revise__lede" id="mr-revise-summary">
          <b>{touches}</b>
          {allowed.length > 0
            ? `, and it may ${allowed.join(", ")}.`
            : ". Text, style and motion only."}
        </p>

        <ProblemNote problem={revise.problem} revise={revise} />

        <div className="mr-actions">
          <Button type="button" variant="ghost" disabled={sending} onClick={revise.back}>
            Back
          </Button>
          <Button
            type="submit"
            variant="primary"
            disabled={sending || notes.length === 0 || !review.switches.proposals}
            aria-describedby="mr-revise-summary"
          >
            {sending ? "Sending…" : revise.inChat ? "Send to chat" : "Ask agent to preview"}
          </Button>
        </div>
      </form>
    </Section>
  );
}

const STEPS = ["queued", "generating", "validating"] as const;
const STEP_LABELS = {
  queued: "Queued",
  generating: "Writing edits",
  validating: "Checking the film",
};

function Working({ revise }: { revise: MotionRevise }) {
  const state = revise.proposal?.state ?? "queued";
  const at = STEPS.indexOf(state as (typeof STEPS)[number]);
  return (
    <Section label="Agent progress">
      <div className="mr-revise__body">
        <header>
          <h3 className="mr-revise__title">Preparing a preview</h3>
          <output className="mr-revise__lede">{PROGRESS_COPY[state] ?? "Working…"}</output>
        </header>
        <ol className="mr-steps">
          {STEPS.map((step, i) => (
            <li
              key={step}
              className={i < at ? "is-done" : undefined}
              aria-current={i === at ? "step" : undefined}
            >
              {STEP_LABELS[step]}
            </li>
          ))}
        </ol>
        <ProblemNote problem={revise.problem} revise={revise} />
      </div>
      <div className="mr-actions">
        <Button variant="ghost" onClick={() => void revise.cancel()}>
          Cancel request
        </Button>
      </div>
    </Section>
  );
}

function Ended({ review }: { review: MotionReview }) {
  const { revise } = review;
  const p = revise.proposal;
  const copy = ENDED_COPY[p?.state ?? "failed"] ?? ENDED_COPY.failed;
  const outcomes = p ? endedOutcomes(p) : [];
  return (
    <Section label="Agent result">
      <div className="mr-revise__body">
        <div role="alert">
          <h3 className="mr-revise__title">{copy?.title}</h3>
          <p className="mr-revise__lede">{copy?.body}</p>
        </div>
        {outcomes.length > 0 ? (
          <Outcomes review={review} outcomes={outcomes} selectable={false} />
        ) : null}
        {p && p.diagnostics.length > 0 ? (
          <details className="mr-details">
            <summary>Details</summary>
            <ul>
              {p.diagnostics.map((d) => (
                <li key={d}>{d}</li>
              ))}
            </ul>
          </details>
        ) : null}
      </div>
      <div className="mr-actions">
        <Button variant="primary" onClick={revise.backToSelection}>
          Back to notes
        </Button>
      </div>
    </Section>
  );
}

function Result({ review }: { review: MotionReview }) {
  const { revise } = review;
  const p = revise.proposal;
  if (!p) return null;
  const accepting = revise.stage === "accepting";
  const scene = review.sceneFor(p.baseVersion);
  const changes = changeViews(p, scene);
  const delta = durationDelta(p.durationDeltaFrames, scene?.fps ?? 30);
  const compare = revise.compare;
  const invalid = compare === null || !compare.after.ok;
  const unverified = !invalid && !revise.afterVerified;
  const next = compare?.nextVersion ?? review.latest + 1;
  const blocked = revise.problem?.kind === "newer" || revise.problem?.kind === "changed";
  return (
    <Section label="Agent preview">
      <div className="mr-revise__body">
        <header>
          <h3 className="mr-revise__title">Preview ready</h3>
          <p className="mr-revise__lede">
            {invalid
              ? "This preview can't play here, so it can't be accepted."
              : unverified
                ? "Review the exact After frame in the comparison, then accept."
                : `Compare Before and After on the film. Accepting saves v${next}.`}
          </p>
        </header>

        <Outcomes review={review} outcomes={p.outcomes} selectable={!accepting} />

        <div>
          <p className="mr-revise__label">
            {changes.length === 1 ? "1 change" : `${changes.length} changes`}
            {delta ? ` · Film ${delta}` : ""}
          </p>
          <ul className="mr-revise__list">
            {changes.map((c) => (
              <li key={c.key}>
                <div className="mr-revise__item">
                  <p className="mr-revise__text">{c.what}</p>
                  <p className="mr-revise__meta">
                    {c.where}
                    {c.when ? <span className="mr-change__when">{` · ${c.when}`}</span> : null}
                  </p>
                </div>
              </li>
            ))}
          </ul>
        </div>

        <ProblemNote problem={revise.problem} revise={revise} />
      </div>
      <div className="mr-actions">
        {!revise.comparing && compare ? (
          <Button variant="secondary" disabled={accepting} onClick={revise.showCompare}>
            Compare again
          </Button>
        ) : null}
        <Button variant="ghost" disabled={accepting} onClick={() => void revise.discard()}>
          Discard
        </Button>
        <Button
          variant="primary"
          disabled={
            accepting ||
            invalid ||
            unverified ||
            blocked ||
            !p.candidateDigest ||
            !review.switches.proposals
          }
          onClick={() => void revise.accept()}
        >
          {accepting ? "Saving…" : `Accept as v${next}`}
        </Button>
        <p className="mr-actions__note">
          {revise.resolve.size === 0
            ? "No notes will be resolved."
            : revise.resolve.size === 1
              ? "1 note will be resolved."
              : `${revise.resolve.size} notes will be resolved.`}
        </p>
      </div>
    </Section>
  );
}

/** Per-note results; addressed notes can be resolved by the accept. */
function Outcomes({
  review,
  outcomes,
  selectable,
}: {
  review: MotionReview;
  outcomes: readonly MotionProposalOutcomeDto[];
  selectable: boolean;
}) {
  const { revise } = review;
  const author = (id: string) =>
    review.views.find((v) => v.root.id === id)?.root.authorLabel ?? "A note";
  return (
    <div>
      <p className="mr-revise__label">Notes</p>
      <ul className="mr-revise__list">
        {outcomes.map((o) => {
          const addressed = o.result === "addressed";
          const tone = addressed ? "mr-outcome--addressed" : "mr-outcome--blocked";
          return (
            <li key={o.rootId} className={tone}>
              {addressed && selectable ? (
                <input
                  type="checkbox"
                  className="mr-outcome__check"
                  aria-label={`Resolve ${author(o.rootId)}'s note when accepting`}
                  checked={revise.resolve.has(o.rootId)}
                  onChange={() => revise.toggleResolve(o.rootId)}
                />
              ) : null}
              <div className="mr-revise__item">
                <p className="mr-revise__meta">
                  <span className="mr-outcome__result">{OUTCOME_LABELS[o.result] ?? o.result}</span>
                  {` · ${author(o.rootId)}`}
                </p>
                <p className="mr-revise__text">{o.summary}</p>
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

const PROBLEM_COPY: Record<ReviseProblem["kind"], { title: string; body: string }> = {
  newer: {
    title: "There's a newer version.",
    body: "Someone saved the film after this started. Nothing was changed; start again from the latest version.",
  },
  changed: {
    title: "A note changed.",
    body: "A selected note was edited, re-pinned or resolved. Review the notes and ask again.",
  },
  denied: { title: "You can't edit this film anymore.", body: "Ask an owner for access." },
  invalid: {
    title: "The request was refused.",
    body: "Shorten the instruction or select fewer notes.",
  },
  offline: { title: "Couldn't reach the server.", body: "Check your connection and try again." },
  paused: { title: PAUSED_COPY.proposals, body: "Existing versions stay viewable." },
};

function ProblemNote({ problem, revise }: { problem: ReviseProblem | null; revise: MotionRevise }) {
  if (!problem) return null;
  const copy = PROBLEM_COPY[problem.kind];
  return (
    <div className="mr-problem" role="alert">
      <span>
        <b>{copy.title}</b> {copy.body}
      </span>
      {problem.kind === "newer" ? (
        <button type="button" className="mr-link" onClick={() => void revise.restart()}>
          Start from the latest version
        </button>
      ) : problem.kind === "changed" && revise.stage !== "confirm" ? (
        <button type="button" className="mr-link" onClick={revise.backToSelection}>
          Back to notes
        </button>
      ) : null}
    </div>
  );
}
