import type { RoutingTestCase, RoutingTestRun } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { ENGINE_LABEL } from "../routing";
import {
  type DefaultAgent,
  changeCopy,
  isGraded,
  mixUps,
  percent,
  runChange,
  runErrorCopy,
} from "../routingTests";

/** The run in progress, or how the newest finished one went and which agents it mixed up. */
export function RoutingRunSummary({
  runs,
  active,
  cases,
  fallback,
  cancelling,
  onCancel,
}: {
  runs: readonly RoutingTestRun[];
  active: RoutingTestRun | null;
  cases: readonly RoutingTestCase[];
  fallback: DefaultAgent;
  cancelling: boolean;
  onCancel: (run: RoutingTestRun) => void;
}) {
  if (active) {
    const waiting = active.status === "queued";
    return (
      <div className="rt-progress">
        <div className="rt-progress__main">
          <span aria-live="polite">
            {waiting
              ? "Waiting to start…"
              : `${active.completedCases} of ${active.totalCases} messages`}
          </span>
          <progress
            max={Math.max(active.totalCases, 1)}
            value={waiting ? undefined : active.completedCases}
            aria-label="Test run progress"
          />
        </div>
        <Button size="sm" variant="ghost" disabled={cancelling} onClick={() => onCancel(active)}>
          {cancelling ? "Cancelling…" : "Cancel"}
        </Button>
      </div>
    );
  }
  const broken = runs[0]?.status === "error" ? runs[0] : null;
  const latest = runs.find(isGraded);
  const pairs = latest ? mixUps(cases, fallback) : [];
  return (
    <>
      {broken ? <p className="rt-note is-bad">{runErrorCopy(broken.errorCode)}</p> : null}
      {latest ? <Score run={latest} runs={runs} /> : null}
      {pairs.length > 0 ? (
        <div className="rt-mix">
          <h4>Mixed up</h4>
          <ul>
            {pairs.map((p) => (
              <li key={`${p.expected}>${p.picked}`}>
                <b>{p.expected}</b> went to <b>{p.picked}</b>
                <span>{p.count === 1 ? "once" : `${p.count} times`}</span>
              </li>
            ))}
          </ul>
          <p>Add example prompts to the agent that should have answered, then run again.</p>
        </div>
      ) : null}
    </>
  );
}

function Score({ run, runs }: { run: RoutingTestRun; runs: readonly RoutingTestRun[] }) {
  const ran = run.totalCases - run.unavailableCases;
  const change = runChange(run, runs);
  const router = run.answeredEngine
    ? [
        ENGINE_LABEL[run.answeredEngine === "decision_model" ? "decision_model" : "llm"],
        run.answeredModel,
      ]
        .filter(Boolean)
        .join(", ")
    : null;
  const when = run.finishedAt ? new Date(run.finishedAt) : null;
  return (
    <div className="rt-score">
      <strong>{percent(run.passRate)}</strong>
      <div>
        <span>
          {run.passedCases} of {ran} went to the right agent
          {run.unavailableCases > 0 ? `, ${run.unavailableCases} couldn't run` : ""}
        </span>
        {change !== null ? <span data-change={Math.sign(change)}>{changeCopy(change)}</span> : null}
        <span className="rt-score__meta">
          {[router, when?.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })]
            .filter(Boolean)
            .join(" · ")}
        </span>
      </div>
    </div>
  );
}
