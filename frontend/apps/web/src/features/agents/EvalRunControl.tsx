import type { AgentEvalRunDto, AgentEvalsResponse } from "@rantai/api-client";
import { Badge, Button, Icon, Segmented, cx } from "@rantai/ui";
import {
  type CheckCopy,
  TRIAL_OPTIONS,
  type Trials,
  callEstimate,
  callEstimateCopy,
  isActiveRun,
  publishCheckCopy,
} from "./evalModel";

export interface EvalRunControlProps {
  evals: AgentEvalsResponse;
  hasUnsaved: boolean;
  trials: Trials;
  onTrials: (trials: Trials) => void;
  starting: boolean;
  cancelling: boolean;
  onRun: () => void;
  onCancel: (run: AgentEvalRunDto) => void;
}

/** Publish check status plus the run / progress / cancel row of the Evals tab. */
export function EvalRunControl({
  evals,
  hasUnsaved,
  trials,
  onTrials,
  starting,
  cancelling,
  onRun,
  onCancel,
}: EvalRunControlProps) {
  const active = isActiveRun(evals.activeRun) ? evals.activeRun : null;
  const check: CheckCopy = active
    ? {
        tone: "accent",
        title: "Run in progress",
        detail: `Checking draft rev ${active.draftRevision}. Publishing unlocks if it passes.`,
      }
    : publishCheckCopy(evals.publishCheck, hasUnsaved);
  const estimate = callEstimate(evals.cases, trials);
  const noCases = evals.cases.length === 0;
  return (
    <section className="ag-eval-run" aria-label="Run evals">
      <div
        className={cx(
          "ag-gate",
          check.tone === "success" && "is-pass",
          (check.tone === "warning" || check.tone === "danger") && "is-block",
        )}
      >
        <div className="ag-gate__copy">
          <Badge tone={check.tone} dot>
            {check.title}
          </Badge>
          <span>{check.detail}</span>
        </div>
      </div>
      {active ? (
        <RunProgress run={active} cancelling={cancelling} onCancel={() => onCancel(active)} />
      ) : (
        <div className="ag-eval-run__row">
          <Segmented<string>
            label="Trials per test case"
            options={TRIAL_OPTIONS}
            value={String(trials)}
            onChange={(v) => onTrials(Number(v) as Trials)}
          />
          <span className="ag-eval-run__estimate">
            {noCases ? "Add a test case to run" : callEstimateCopy(estimate)}
          </span>
          <Button
            size="sm"
            variant="primary"
            disabled={starting || noCases || hasUnsaved}
            icon={<Icon name="zap" size={13} />}
            onClick={onRun}
          >
            {starting ? "Starting…" : "Run evals"}
          </Button>
        </div>
      )}
    </section>
  );
}

function RunProgress({
  run,
  cancelling,
  onCancel,
}: {
  run: AgentEvalRunDto;
  cancelling: boolean;
  onCancel: () => void;
}) {
  const total = Math.max(run.totalTrials, 1);
  const label =
    run.status === "queued"
      ? "Waiting to start…"
      : `Running · ${run.completedTrials} / ${run.totalTrials} trials`;
  return (
    <div className="ag-eval-run__row">
      <div className="ag-eval-progress">
        <span className="ag-eval-progress__label" aria-live="polite">
          {label}
        </span>
        <progress
          className="ag-eval-progress__bar"
          max={total}
          value={run.status === "queued" ? undefined : run.completedTrials}
          aria-label="Eval run progress"
        />
      </div>
      <Button size="sm" variant="ghost" disabled={cancelling} onClick={onCancel}>
        {cancelling ? "Cancelling…" : "Cancel"}
      </Button>
    </div>
  );
}
