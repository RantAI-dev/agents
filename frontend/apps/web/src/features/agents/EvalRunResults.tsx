import type { AgentEvalRunDto, EvalCaseOutcomeDto, EvalTrialOutcomeDto } from "@rantai/api-client";
import { Badge, Icon, cx } from "@rantai/ui";
import { formatPublishedAt } from "./agentHistory";
import { caseRate, resultLabel, resultTone, runErrorCopy } from "./evalModel";

export function formatDuration(ms: number): string {
  if (ms < 1000) return `${ms} ms`;
  const s = ms / 1000;
  if (s < 60) return `${s.toFixed(1)} s`;
  const m = Math.floor(s / 60);
  return `${m} min ${Math.round(s - m * 60)} s`;
}

function trialsLabel(trials: number): string {
  if (trials === 1) return "Quick";
  if (trials === 5) return "Thorough";
  return "Standard";
}

const TOOL_STATUS: Record<string, string> = {
  ok: "ran",
  failed: "failed",
  approval_required: "needs approval, so it can't run in an eval",
};

/** The latest finished run, case by case, then a short history of earlier runs. */
export function EvalRunResults({
  latest,
  recentRuns,
}: {
  latest: AgentEvalRunDto;
  recentRuns: readonly AgentEvalRunDto[];
}) {
  const passedCases = latest.results.filter((r) => r.result === "passed").length;
  const runError = runErrorCopy(latest.errorCode);
  return (
    <section className="ag-eval-section" aria-label="Latest eval run">
      <header className="ag-eval-section__head">
        <h3>Latest run</h3>
        <span className="ag-eval-meta">
          Draft rev {latest.draftRevision} · {trialsLabel(latest.trials)} ({latest.trials}{" "}
          {latest.trials === 1 ? "trial" : "trials"}) · {passedCases}/{latest.results.length} cases
          passed
          {latest.judgeModel ? ` · Judged by ${latest.judgeModel}` : ""}
        </span>
      </header>
      {runError ? (
        <p className="ag-error" role="alert">
          {runError}
        </p>
      ) : null}
      {latest.status === "cancelled" ? <p className="ag-muted">This run was cancelled.</p> : null}
      {latest.detailsHidden ? (
        <p className="ag-muted">
          Only the person who ran this can see replies and notes. Run it yourself to see yours.
        </p>
      ) : null}
      {latest.results.length > 0 ? (
        <ul className="ag-eval-results" aria-label="Results by test case">
          {latest.results.map((r) => (
            <CaseResult key={r.caseId} outcome={r} />
          ))}
        </ul>
      ) : null}
      {recentRuns.length > 1 ? <RecentRuns runs={recentRuns} /> : null}
    </section>
  );
}

function CaseResult({ outcome: r }: { outcome: EvalCaseOutcomeDto }) {
  return (
    <li className={cx("ag-eval-card", r.result === "passed" ? "is-pass" : "is-fail")}>
      <details className="ag-eval-result">
        <summary>
          <Icon
            name="chevron-right"
            size={13}
            className="ag-eval-result__chev"
            aria-hidden="true"
          />
          <span className="ag-eval-card__title">{r.name}</span>
          <span className="ag-eval-result__tags">
            {r.flaky ? (
              <Badge tone="warning" title="Some trials passed and some failed">
                Flaky
              </Badge>
            ) : null}
            <span className="ag-eval-rate" title="Passing trials out of graded trials">
              {caseRate(r)}
              {r.errors > 0 ? ` · ${r.errors} ${r.errors === 1 ? "error" : "errors"}` : ""}
            </span>
            <Badge tone={resultTone(r.result)} dot>
              {resultLabel(r.result)}
            </Badge>
          </span>
        </summary>
        <ol className="ag-eval-trials">
          {r.trials.map((t, i) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: trials are ordered and immutable
            <TrialDetail key={i} index={i} trial={t} />
          ))}
        </ol>
      </details>
    </li>
  );
}

function TrialDetail({ index, trial: t }: { index: number; trial: EvalTrialOutcomeDto }) {
  return (
    <li className="ag-eval-trial">
      <div className="ag-eval-trial__head">
        <span>Trial {index + 1}</span>
        <Badge tone={resultTone(t.status)}>{resultLabel(t.status)}</Badge>
        <span className="ag-eval-meta">{formatDuration(t.elapsedMs)}</span>
      </div>
      {t.criteria.length > 0 ? (
        <ul className="ag-eval-criteria" aria-label="What a good answer does">
          {t.criteria.map((c) => (
            <li key={c.index} className={c.met ? "is-met" : "is-unmet"}>
              <Icon name={c.met ? "check" : "x"} size={13} aria-hidden="true" />
              <span>
                <span className="sr-only">{c.met ? "Met: " : "Not met: "}</span>
                {c.reason || `Point ${c.index + 1}`}
              </span>
            </li>
          ))}
        </ul>
      ) : null}
      {t.failureReasons.length > 0 ? (
        <ul className="ag-eval-reasons">
          {t.failureReasons.map((reason) => (
            <li key={reason}>{reason}</li>
          ))}
        </ul>
      ) : null}
      {t.toolStatuses.length > 0 ? (
        <p className="ag-eval-tools">
          {t.toolStatuses.map((s, i) => (
            <span key={`${s.name}-${i}`} className={cx(s.status !== "ok" && "is-warn")}>
              <span className="ag-mono">{s.name}</span> {TOOL_STATUS[s.status] ?? s.status}
            </span>
          ))}
        </p>
      ) : null}
      {t.replyPreview ? <p className="ag-eval-preview">{t.replyPreview}</p> : null}
    </li>
  );
}

function RecentRuns({ runs }: { runs: readonly AgentEvalRunDto[] }) {
  return (
    <div className="ag-table-wrap">
      <table className="ag-table" aria-label="Recent eval runs">
        <thead>
          <tr>
            <th>Draft rev</th>
            <th>Result</th>
            <th>Trials</th>
            <th className="is-num">Pass rate</th>
            <th className="is-num">Duration</th>
            <th>Run at</th>
          </tr>
        </thead>
        <tbody>
          {runs.map((run) => (
            <tr key={run.id}>
              <td className="ag-mono">rev {run.draftRevision}</td>
              <td>
                <Badge tone={resultTone(run.status)} dot>
                  {resultLabel(run.status)}
                </Badge>
              </td>
              <td>{run.trials}</td>
              <td className="is-num">
                {run.passRate == null ? "—" : `${Math.round(run.passRate * 100)}%`}
              </td>
              <td className="is-num">{formatDuration(run.durationMs)}</td>
              <td>{formatPublishedAt(run.finishedAt ?? run.createdAt)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
