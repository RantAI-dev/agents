import type { AgentDto, AgentEvalRunDto, AgentEvalsResponse, RantaiApi } from "@rantai/api-client";
import { ApiRequestError } from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon, cx } from "@rantai/ui";
import { useEffect, useState } from "react";
import { type Resource, failureCopy, failureOf, settle } from "../../lib/resource";
import { EvalCaseForm } from "./EvalCaseForm";
import { EvalRunControl } from "./EvalRunControl";
import { EvalRunResults } from "./EvalRunResults";
import { MAX_EVAL_CASES, type Trials, checksSummary, resultLabel, resultTone } from "./evalModel";
import "./agentEvals.css";

export interface EvalsPaneProps {
  api: RantaiApi;
  agent: AgentDto;
  hasUnsaved: boolean;
  /** The editor's eval state; the editor polls it while a run is active. Fetched here when absent. */
  initialEvals?: AgentEvalsResponse;
  onEvalsChanged?: (next: AgentEvalsResponse) => void;
}

/** Test cases, the run control, and the latest results for one agent. */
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
  const [form, setForm] = useState<"new" | string | null>(null);
  const [trials, setTrials] = useState<Trials>(3);
  const [starting, setStarting] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [busyCase, setBusyCase] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialEvals) {
      setState({ kind: "ready", data: initialEvals });
      return;
    }
    let active = true;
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

  // The publish check is computed on the server, so every change re-reads it.
  const refresh = async () => {
    try {
      apply(await api.listAgentEvals(agent.id));
    } catch (err) {
      setError(failureOf(err).message);
    }
  };

  const removeCase = async (caseId: string) => {
    setBusyCase(caseId);
    setError(null);
    try {
      await api.deleteAgentEvalCase(agent.id, caseId);
      await refresh();
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyCase(null);
    }
  };

  const run = async () => {
    if (state.kind !== "ready") return;
    setStarting(true);
    setError(null);
    try {
      const started = await api.runAgentEvals(agent.id, { trials });
      apply({ ...state.data, activeRun: started });
    } catch (err) {
      if (err instanceof ApiRequestError && err.code === "eval_run_active") {
        setError("A run is already going for this agent.");
        await refresh();
      } else {
        setError(failureOf(err).message);
      }
    } finally {
      setStarting(false);
    }
  };

  const cancel = async (active: AgentEvalRunDto) => {
    setCancelling(true);
    setError(null);
    try {
      await api.cancelAgentEvalRun(agent.id, active.id);
    } catch (err) {
      // 409: it finished on its own meanwhile; the refresh below shows the result.
      if (!(err instanceof ApiRequestError && err.status === 409)) {
        setError(failureOf(err).message);
      }
    } finally {
      await refresh();
      setCancelling(false);
    }
  };

  if (state.kind === "loading") {
    return (
      <div className="ag-pane">
        <span className="ag-muted">Loading evals…</span>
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
  const latest = data.recentRuns[0] ?? null;
  const lastResult = new Map((latest?.results ?? []).map((r) => [r.caseId, r]));
  const atLimit = data.cases.length >= MAX_EVAL_CASES;
  const saved = () => {
    setForm(null);
    void refresh();
  };

  return (
    <div className="ag-pane">
      <EvalRunControl
        evals={data}
        hasUnsaved={hasUnsaved}
        trials={trials}
        onTrials={setTrials}
        starting={starting}
        cancelling={cancelling}
        onRun={() => void run()}
        onCancel={(r) => void cancel(r)}
      />

      {error ? (
        <p className="ag-error" role="alert">
          {error}
        </p>
      ) : null}

      <section className="ag-eval-section" aria-label="Test cases">
        <header className="ag-eval-section__head">
          <h3>
            Test cases <span className="ag-eval-count">{data.cases.length}</span>
          </h3>
          <Button
            size="sm"
            variant="ghost"
            icon={<Icon name="plus" size={13} />}
            disabled={atLimit || form === "new"}
            title={atLimit ? `An agent can have up to ${MAX_EVAL_CASES} test cases.` : undefined}
            onClick={() => setForm("new")}
          >
            Add test case
          </Button>
        </header>
        {form === "new" ? (
          <EvalCaseForm
            api={api}
            agentId={agent.id}
            mode={{ kind: "create" }}
            onSaved={saved}
            onCancel={() => setForm(null)}
          />
        ) : null}
        {data.cases.length === 0 && form !== "new" ? (
          <EmptyState
            icon="check"
            title="No test cases yet"
            description="Save a good exchange from the Test panel, or add one here. Each case is checked on every draft before it can go live."
          />
        ) : (
          <ul className="ag-eval-cases" aria-label="Test cases">
            {data.cases.map((c) =>
              form === c.id ? (
                <li key={c.id}>
                  <EvalCaseForm
                    api={api}
                    agentId={agent.id}
                    mode={{ kind: "edit", testCase: c }}
                    onSaved={saved}
                    onCancel={() => setForm(null)}
                  />
                </li>
              ) : (
                <li key={c.id} className="ag-eval-card">
                  <div className="ag-eval-card__head">
                    <span className="ag-eval-card__title">{c.name}</span>
                    <span className="ag-eval-card__actions">
                      {lastResult.get(c.id) ? (
                        <Badge tone={resultTone(lastResult.get(c.id)?.result ?? "")} dot>
                          {resultLabel(lastResult.get(c.id)?.result ?? "")}
                        </Badge>
                      ) : null}
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busyCase !== null}
                        aria-label={`Edit test case ${c.name}`}
                        onClick={() => setForm(c.id)}
                      >
                        Edit
                      </Button>
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busyCase !== null}
                        aria-label={`Delete test case ${c.name}`}
                        onClick={() => void removeCase(c.id)}
                      >
                        {busyCase === c.id ? "Deleting…" : "Delete"}
                      </Button>
                    </span>
                  </div>
                  <p className="ag-eval-card__prompt">{c.prompt}</p>
                  <span
                    className={cx(
                      "ag-eval-meta",
                      checksSummary(c) === "No checks" && "ag-eval-meta--warn",
                    )}
                  >
                    {checksSummary(c)}
                    {c.history.length > 0 ? ` · ${c.history.length} earlier messages` : ""}
                    {c.source === "test_panel" ? " · From Test" : ""}
                  </span>
                </li>
              ),
            )}
          </ul>
        )}
      </section>

      {latest ? <EvalRunResults latest={latest} recentRuns={data.recentRuns} /> : null}
    </div>
  );
}
