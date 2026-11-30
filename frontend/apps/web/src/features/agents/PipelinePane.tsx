import type { PipelineDto, PipelineRunDto, RantaiApi } from "@rantai/api-client";
import { Badge, Button, EmptyState, Eyebrow, Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import { type Resource, failureCopy, failureOf, settle } from "../../lib/resource";
import { runTone, startRun } from "../tools/tools";
import { type AgentDraft, toggleId } from "./agentDraft";

export interface PipelinePaneProps {
  api: RantaiApi;
  /** Optional editor draft binding so authors can attach/detach pipelines to this agent. */
  draft?: AgentDraft;
  onChange?: (draft: AgentDraft) => void;
  /** Preloaded pipelines (tests); otherwise fetched on mount. */
  initialPipelines?: PipelineDto[];
}

/** Workspace pipelines, bindable as callable agent tools and runnable right from the editor. */
export function PipelinePane({ api, draft, onChange, initialPipelines }: PipelinePaneProps) {
  const [pipelines, setPipelines] = useState<Resource<PipelineDto[]>>(
    initialPipelines ? { kind: "ready", data: initialPipelines } : { kind: "loading" },
  );
  const [runs, setRuns] = useState<Record<string, PipelineRunDto>>({});
  const [running, setRunning] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (initialPipelines) return;
    let active = true;
    void settle(async () => (await api.listPipelines()).data).then((r) => {
      if (active) setPipelines(r);
    });
    return () => {
      active = false;
    };
  }, [api, initialPipelines]);

  const run = (p: PipelineDto) => {
    setRunning(p.id);
    setError(null);
    startRun(api, p.id)
      .then((r) => setRuns((all) => ({ ...all, [p.id]: r })))
      .catch((err) => setError(failureOf(err).message))
      .finally(() => setRunning(null));
  };

  if (pipelines.kind === "loading") {
    return (
      <div className="ag-pane">
        <span className="ag-muted">Loading pipelines…</span>
      </div>
    );
  }
  if (pipelines.kind === "error") {
    return (
      <div className="ag-pane">
        <EmptyState
          icon="alert"
          title="Pipelines didn't load"
          description={failureCopy(pipelines.reason)}
        />
      </div>
    );
  }
  if (pipelines.data.length === 0) {
    return (
      <div className="ag-pane">
        <EmptyState
          icon="zap"
          title="No pipelines yet"
          description="Build one under Tools → Pipelines."
        />
      </div>
    );
  }
  return (
    <div className="ag-pane">
      <Eyebrow count={pipelines.data.length}>Workspace pipelines</Eyebrow>
      <ul className="ag-list" aria-label="Pipelines">
        {pipelines.data.map((p) => {
          const last = runs[p.id];
          const tone = last ? runTone(last.status) : null;
          const gated = p.steps.filter((s) => s.requiresApproval).length;
          const bound = draft ? draft.pipelineIds.includes(p.id) : false;
          return (
            <li key={p.id} className="ag-list__row ag-pipe">
              {draft && onChange ? (
                <label className="ag-check">
                  <input
                    type="checkbox"
                    aria-label={`Bind pipeline ${p.name}`}
                    checked={bound}
                    onChange={() =>
                      onChange({ ...draft, pipelineIds: toggleId(draft.pipelineIds, p.id) })
                    }
                  />
                  <span className="ag-list__text">
                    <b>{p.name}</b>
                    <span>
                      {p.steps.length} {p.steps.length === 1 ? "step" : "steps"}
                      {gated > 0 ? ` · ${gated} need approval` : ""}
                      {p.description ? ` · ${p.description}` : ""}
                    </span>
                  </span>
                </label>
              ) : (
                <span className="ag-list__text">
                  <b>{p.name}</b>
                  <span>
                    {p.steps.length} {p.steps.length === 1 ? "step" : "steps"}
                    {gated > 0 ? ` · ${gated} need approval` : ""}
                    {p.description ? ` · ${p.description}` : ""}
                  </span>
                </span>
              )}
              {tone ? (
                <Badge tone={tone.tone} dot data-status={last?.status}>
                  {tone.label}
                </Badge>
              ) : null}
              <Button
                size="sm"
                disabled={running !== null}
                icon={<Icon name="zap" size={13} />}
                aria-label={`Run ${p.name}`}
                onClick={() => run(p)}
              >
                {running === p.id ? "Running…" : "Run"}
              </Button>
            </li>
          );
        })}
      </ul>
      {error ? (
        <p className="ag-error" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}
