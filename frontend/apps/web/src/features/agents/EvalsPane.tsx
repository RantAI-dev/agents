import type { AgentDto, AgentEvalRunDto, AgentEvalsResponse, RantaiApi } from "@rantai/api-client";
import { Badge, Button, EmptyState, Eyebrow, Icon, cx } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import { type Resource, failureCopy, failureOf, settle } from "../../lib/resource";
import { formatPublishedAt } from "./agentHistory";
import "./agentEvals.css";

export interface EvalsPaneProps {
  api: RantaiApi;
  agent: AgentDto;
  hasUnsaved: boolean;
  /** Preloaded eval state (tests or parent cache); otherwise fetched on mount. */
  initialEvals?: AgentEvalsResponse;
  onEvalsChanged?: (next: AgentEvalsResponse) => void;
}

function splitCsv(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

/** Tenant-scoped Eval Suite & revision-keyed Publish Gate controls. */
export function EvalsPane({
  api,
  agent,
  hasUnsaved,
  initialEvals,
  onEvalsChanged,
}: EvalsPaneProps) {
  const [state, setState] = useState<Resource<AgentEvalsResponse>>(
    initialEvals ? { kind: "ready", data: initialEvals } : { kind: "loading" },
  );
  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [prompt, setPrompt] = useState("");
  const [expected, setExpected] = useState("");
  const [forbidden, setForbidden] = useState("");
  const [tools, setTools] = useState("");
  const [running, setRunning] = useState(false);
  const [busyCase, setBusyCase] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialEvals) {
      setState({ kind: "ready", data: initialEvals });
      return;
    }
    let active = true;
    setState({ kind: "loading" });
    void settle(() => api.listAgentEvals(agent.id)).then((res) => {
      if (!active) return;
      setState(res);
      if (res.kind === "ready") onEvalsChanged?.(res.data);
    });
    return () => {
      active = false;
    };
  }, [api, agent.id, initialEvals, onEvalsChanged]);

  const apply = (next: AgentEvalsResponse) => {
    setState({ kind: "ready", data: next });
    onEvalsChanged?.(next);
  };

  const createCase = async (e: FormEvent) => {
    e.preventDefault();
    if (state.kind !== "ready") return;
    if (!name.trim() || !prompt.trim()) return;
    setBusyCase("new");
    setError(null);
    try {
      const created = await api.createAgentEvalCase(agent.id, {
        name: name.trim(),
        prompt: prompt.trim(),
        expectedContains: splitCsv(expected),
        forbiddenContains: splitCsv(forbidden),
        expectedTools: splitCsv(tools),
      });
      const next: AgentEvalsResponse = {
        ...state.data,
        cases: [...state.data.cases, created],
        gateRequired: true,
        latestPassedForCurrentDraft: false,
      };
      apply(next);
      setName("");
      setPrompt("");
      setExpected("");
      setForbidden("");
      setTools("");
      setAdding(false);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyCase(null);
    }
  };

  const removeCase = async (caseId: string) => {
    if (state.kind !== "ready") return;
    setBusyCase(caseId);
    setError(null);
    try {
      await api.deleteAgentEvalCase(agent.id, caseId);
      const remaining = state.data.cases.filter((c) => c.id !== caseId);
      apply({
        ...state.data,
        cases: remaining,
        gateRequired: remaining.length > 0,
      });
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyCase(null);
    }
  };

  const runSuite = async () => {
    if (state.kind !== "ready") return;
    setRunning(true);
    setError(null);
    try {
      const run: AgentEvalRunDto = await api.runAgentEvals(agent.id);
      const recentRuns = [run, ...state.data.recentRuns].slice(0, 12);
      const passed =
        run.draftRevision === state.data.currentDraftRevision && run.status === "passed";
      apply({
        ...state.data,
        recentRuns,
        latestPassedForCurrentDraft: passed || state.data.latestPassedForCurrentDraft,
      });
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setRunning(false);
    }
  };

  if (state.kind === "loading") {
    return (
      <div className="ag-pane">
        <span className="ag-muted">Loading eval suite…</span>
      </div>
    );
  }
  if (state.kind === "error") {
    return (
      <div className="ag-pane">
        <EmptyState
          icon="alert"
          title="Evals didn't load"
          description={failureCopy(state.reason)}
        />
      </div>
    );
  }

  const data = state.data;
  const gatePassed = data.gateRequired && data.latestPassedForCurrentDraft && !hasUnsaved;
  const gateBlocked = data.gateRequired && (!data.latestPassedForCurrentDraft || hasUnsaved);
  const latestRun = data.recentRuns[0] ?? null;

  return (
    <div className="ag-pane">
      <div className={cx("ag-gate", gatePassed && "is-pass", gateBlocked && "is-block")}>
        <div className="ag-gate__copy">
          <Badge tone={gatePassed ? "success" : gateBlocked ? "warning" : "neutral"} dot>
            {gatePassed
              ? "Publish gate passed"
              : gateBlocked
                ? "Publish gate required"
                : "No gate active"}
          </Badge>
          <span>
            {gatePassed
              ? `Draft rev ${data.currentDraftRevision} verified by evals.`
              : gateBlocked
                ? hasUnsaved
                  ? "Save your draft edits, then run evals before publishing."
                  : `Run evals on draft rev ${data.currentDraftRevision} before publishing.`
                : "Add test cases to verify answers and tool calls before publishing."}
          </span>
        </div>
        <div className="ag-gate__actions">
          <Button
            size="sm"
            variant="ghost"
            icon={<Icon name="plus" size={13} />}
            onClick={() => setAdding((v) => !v)}
          >
            {adding ? "Close form" : "Add case"}
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={running || data.cases.length === 0}
            icon={<Icon name="zap" size={13} />}
            onClick={() => void runSuite()}
          >
            {running ? "Running evals…" : "Run Evals"}
          </Button>
        </div>
      </div>

      {error ? (
        <p className="ag-error" role="alert">
          {error}
        </p>
      ) : null}

      {adding ? (
        <form
          className="ag-eval-form"
          aria-label="Add eval case"
          onSubmit={(e) => void createCase(e)}
        >
          <label className="ag-field">
            <span>Case name</span>
            <input
              value={name}
              placeholder="e.g. Cites leave policy accurately"
              onChange={(e) => setName(e.target.value)}
            />
          </label>
          <label className="ag-field">
            <span>Test prompt</span>
            <textarea
              rows={3}
              value={prompt}
              placeholder="What is the annual leave entitlement?"
              onChange={(e) => setPrompt(e.target.value)}
            />
          </label>
          <div className="ag-eval-form__grid">
            <label className="ag-field">
              <span>Expected text (comma-separated)</span>
              <input
                value={expected}
                placeholder="12 days, HR policy"
                onChange={(e) => setExpected(e.target.value)}
              />
            </label>
            <label className="ag-field">
              <span>Forbidden text (comma-separated)</span>
              <input
                value={forbidden}
                placeholder="I don't know, internal secret"
                onChange={(e) => setForbidden(e.target.value)}
              />
            </label>
            <label className="ag-field">
              <span>Expected tools (comma-separated)</span>
              <input
                value={tools}
                placeholder="kb_search, lookup_ticket"
                onChange={(e) => setTools(e.target.value)}
              />
            </label>
          </div>
          <div className="ag-eval-form__actions">
            <Button size="sm" variant="ghost" onClick={() => setAdding(false)}>
              Cancel
            </Button>
            <Button
              type="submit"
              size="sm"
              variant="primary"
              disabled={busyCase !== null || !name.trim() || !prompt.trim()}
            >
              {busyCase === "new" ? "Saving…" : "Save case"}
            </Button>
          </div>
        </form>
      ) : null}

      <Eyebrow count={data.cases.length}>Eval cases</Eyebrow>
      {data.cases.length === 0 ? (
        <EmptyState
          icon="check"
          title="No eval cases yet"
          description="Add a prompt and expected substrings or tools to check every draft before publishing."
        />
      ) : (
        <ul className="ag-eval-cases" aria-label="Eval cases">
          {data.cases.map((c) => (
            <li key={c.id} className="ag-eval-card">
              <div className="ag-eval-card__head">
                <span className="ag-eval-card__title">{c.name}</span>
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busyCase !== null}
                  aria-label={`Delete eval case ${c.name}`}
                  onClick={() => void removeCase(c.id)}
                >
                  Delete
                </Button>
              </div>
              <p className="ag-eval-card__prompt">{c.prompt}</p>
              <div className="ag-eval-card__chips">
                {c.expectedContains.map((t) => (
                  <span key={`exp-${t}`} className="ag-eval-chip ag-eval-chip--ok">
                    + “{t}”
                  </span>
                ))}
                {c.forbiddenContains.map((t) => (
                  <span key={`forb-${t}`} className="ag-eval-chip ag-eval-chip--no">
                    − “{t}”
                  </span>
                ))}
                {c.expectedTools.map((t) => (
                  <span key={`tool-${t}`} className="ag-eval-chip">
                    tool:{t}
                  </span>
                ))}
              </div>
            </li>
          ))}
        </ul>
      )}

      {latestRun ? (
        <>
          <Eyebrow
            count={latestRun.totalCount}
          >{`Latest run · rev ${latestRun.draftRevision} (${latestRun.passedCount}/${latestRun.totalCount} passed)`}</Eyebrow>
          <ul className="ag-eval-results" aria-label="Latest eval results">
            {latestRun.results.map((r) => (
              <li key={r.caseId} className={cx("ag-eval-card", r.passed ? "is-pass" : "is-fail")}>
                <div className="ag-eval-card__head">
                  <span className="ag-eval-card__title">{r.name}</span>
                  <div className="ag-gate__actions">
                    <span className="ag-eval-chip">{r.elapsedMs}ms</span>
                    <Badge tone={r.passed ? "success" : "danger"} dot>
                      {r.passed ? "Passed" : "Failed"}
                    </Badge>
                  </div>
                </div>
                {r.failureReasons.length > 0 ? (
                  <ul className="ag-eval-reasons">
                    {r.failureReasons.map((reason) => (
                      <li key={reason}>{reason}</li>
                    ))}
                  </ul>
                ) : null}
                {r.toolsCalled.length > 0 ? (
                  <div className="ag-eval-card__chips">
                    {Array.from(new Set(r.toolsCalled)).map((t) => (
                      <span key={t} className="ag-eval-chip">
                        called:{t}
                      </span>
                    ))}
                  </div>
                ) : null}
                {r.replyPreview ? <p className="ag-eval-preview">{r.replyPreview}</p> : null}
              </li>
            ))}
          </ul>
          {data.recentRuns.length > 1 ? (
            <div className="ag-table-wrap">
              <table className="ag-table" aria-label="Recent eval runs">
                <thead>
                  <tr>
                    <th>Draft rev</th>
                    <th>Status</th>
                    <th className="is-num">Score</th>
                    <th className="is-num">Duration</th>
                    <th>Run at</th>
                  </tr>
                </thead>
                <tbody>
                  {data.recentRuns.map((run) => (
                    <tr key={run.id}>
                      <td className="ag-mono">rev {run.draftRevision}</td>
                      <td>
                        <Badge tone={run.status === "passed" ? "success" : "danger"} dot>
                          {run.status === "passed" ? "Passed" : "Failed"}
                        </Badge>
                      </td>
                      <td className="is-num">
                        {run.passedCount}/{run.totalCount}
                      </td>
                      <td className="is-num">{run.durationMs}ms</td>
                      <td>{formatPublishedAt(run.createdAt)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : null}
        </>
      ) : null}
    </div>
  );
}
