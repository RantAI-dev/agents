import type { PipelineDto, PipelineRunDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, Modal } from "@rantai/ui";
import { useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { approveAndResumePipelineRun, formatLocalTime, runTone } from "./tools";

export interface PipelineRunHistoryModalProps {
  api: RantaiApi;
  pipeline: PipelineDto;
  onClose: () => void;
  onRunUpdated?: (run: PipelineRunDto) => void;
}

/** Persistent run history viewer with cursor pagination, step output inspection, and resume. */
export function PipelineRunHistoryModal({
  api,
  pipeline,
  onClose,
  onRunUpdated,
}: PipelineRunHistoryModalProps) {
  const [runs, setRuns] = useState<PipelineRunDto[]>([]);
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMore, setLoadingMore] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const page = await api.listPipelineRuns(pipeline.id);
      setRuns(page.data);
      setNextCursor(page.nextCursor ?? null);
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoading(false);
    }
  }, [api, pipeline.id]);

  const loadMore = async () => {
    if (!nextCursor) return;
    setLoadingMore(true);
    try {
      const page = await api.listPipelineRuns(pipeline.id, nextCursor);
      setRuns((prev) => [...prev, ...page.data]);
      setNextCursor(page.nextCursor ?? null);
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoadingMore(false);
    }
  };

  useEffect(() => {
    void load();
  }, [load]);

  const replaceRun = (next: PipelineRunDto) => {
    setRuns((prev) => prev.map((r) => (r.id === next.id ? next : r)));
    onRunUpdated?.(next);
  };

  const approveResume = async (run: PipelineRunDto) => {
    setBusyId(run.id);
    setError(null);
    try {
      const next = await approveAndResumePipelineRun(api, run);
      replaceRun(next);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyId(null);
    }
  };

  const denyAndStop = async (run: PipelineRunDto) => {
    setBusyId(run.id);
    setError(null);
    try {
      const waiting = run.stepStates.find((st) => st.status === "awaiting_approval");
      if (waiting?.invocationId) {
        await api.decideMcpRequest(waiting.invocationId, { decision: "denied" });
        const next = await api.resumePipelineRun(run.id, {});
        replaceRun(next);
      } else {
        const next = await api.cancelPipelineRun(run.id);
        replaceRun(next);
      }
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyId(null);
    }
  };

  const cancelRun = async (run: PipelineRunDto) => {
    setBusyId(run.id);
    setError(null);
    try {
      const next = await api.cancelPipelineRun(run.id);
      replaceRun(next);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyId(null);
    }
  };

  return (
    <Modal open onClose={onClose} title={`Run history · ${pipeline.name}`}>
      <div className="tl-form">
        <div className="tl-section__head">
          <h3 className="tl-subhead">Durable runs ({runs.length})</h3>
          <Button size="sm" variant="ghost" disabled={loading} onClick={() => void load()}>
            Refresh
          </Button>
        </div>
        {error ? (
          <p className="tl-error" role="alert">
            {error}
          </p>
        ) : null}
        {loading ? (
          <div className="tl-skel" aria-busy="true" aria-label="Loading run history" />
        ) : runs.length === 0 ? (
          <EmptyState
            icon="history"
            title="No persisted runs yet"
            description="Run this pipeline to inspect versioned step attempts and approval decisions."
          />
        ) : (
          <>
            <ul className="tl-cards">
              {runs.map((run) => {
                const tone = runTone(run.status);
                const busy = busyId === run.id;
                const canResume = run.status === "awaiting_approval";
                const canCancel = run.status === "pending" || run.status === "awaiting_approval";
                return (
                  <li key={run.id} className="tl-card">
                    <div className="tl-card__head">
                      <div className="tl-card__meta">
                        <span className="tl-card__name rai-mono">
                          v{run.pipelineVersion ?? pipeline.version} · {run.id.slice(0, 8)}
                        </span>
                        <span className="tl-card__sub">
                          {formatLocalTime(run.createdAt)}
                          {run.idempotencyKey ? ` · key:${run.idempotencyKey}` : ""}
                        </span>
                      </div>
                      <div className="tl-card__actions">
                        <Badge tone={tone.tone} dot>
                          {tone.label}
                        </Badge>
                        {canResume ? (
                          <Button
                            size="sm"
                            variant="primary"
                            disabled={busy}
                            onClick={() => void approveResume(run)}
                          >
                            {busy ? "Resuming…" : "Approve & Resume"}
                          </Button>
                        ) : null}
                        {canResume ? (
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={busy}
                            onClick={() => void denyAndStop(run)}
                          >
                            Deny
                          </Button>
                        ) : null}
                        {canCancel ? (
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={busy}
                            onClick={() => void cancelRun(run)}
                          >
                            Cancel
                          </Button>
                        ) : null}
                      </div>
                    </div>
                    {run.errorSummary ? (
                      <p className="tl-error" role="alert">
                        {run.errorSummary}
                      </p>
                    ) : null}
                    {run.outputsRedacted ? (
                      <p className="tl-note">
                        Step outputs are withheld — only the user who started this run can inspect
                        payloads.
                      </p>
                    ) : null}
                    <ol className="tl-run">
                      {run.stepStates.map((st) => {
                        const stTone = runTone(st.status);
                        return (
                          <li key={`${run.id}-${st.index}`} className="tl-run__step">
                            <span className="tl-step__n">{st.index + 1}</span>
                            <span className="tl-run__name">
                              {pipeline.steps[st.index]?.name ?? `Step ${st.index + 1}`}
                            </span>
                            {st.attempt ? (
                              <span className="tl-note rai-mono">#{st.attempt}</span>
                            ) : null}
                            <Badge tone={stTone.tone} dot>
                              {stTone.label}
                            </Badge>
                            {st.error ? <span className="tl-error">{st.error}</span> : null}
                            {st.outputWithheld ? (
                              <span className="tl-note">
                                Output withheld: it used a source you can no longer read.
                              </span>
                            ) : null}
                            {st.output !== undefined && st.output !== null ? (
                              <details className="tl-disclosure">
                                <summary>Output</summary>
                                <div className="tl-disclosure__body">
                                  <pre className="tl-pre rai-mono">
                                    {typeof st.output === "string"
                                      ? st.output
                                      : JSON.stringify(st.output, null, 2)}
                                  </pre>
                                </div>
                              </details>
                            ) : null}
                          </li>
                        );
                      })}
                    </ol>
                  </li>
                );
              })}
            </ul>
            {nextCursor ? (
              <div className="tl-form__actions">
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={loadingMore}
                  onClick={() => void loadMore()}
                >
                  {loadingMore ? "Loading…" : "Load more"}
                </Button>
              </div>
            ) : null}
          </>
        )}
      </div>
    </Modal>
  );
}
