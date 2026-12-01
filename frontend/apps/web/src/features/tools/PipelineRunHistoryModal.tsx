import type { PipelineDto, PipelineRunDto } from "@rantai/api-client";
import { Badge, Button, Modal } from "@rantai/ui";
import { useCallback, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { approveAndResumePipelineRun, runTone } from "./tools";

export interface PipelineRunHistoryModalProps {
  api: RantaiApi;
  pipeline: PipelineDto;
  onClose: () => void;
  onRunUpdated?: (run: PipelineRunDto) => void;
}

/** Persistent run history viewer with per-run Approve & Resume, Deny, and Cancel controls. */
export function PipelineRunHistoryModal({
  api,
  pipeline,
  onClose,
  onRunUpdated,
}: PipelineRunHistoryModalProps) {
  const [runs, setRuns] = useState<PipelineRunDto[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const page = await api.listPipelineRuns(pipeline.id);
      setRuns(page.data);
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setLoading(false);
    }
  }, [api, pipeline.id]);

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
      <div className="tl-conn">
        <div className="tl-section__head">
          <span className="tl-eyebrow">Durable runs ({runs.length})</span>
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
          <p className="tl-note">Loading runs…</p>
        ) : runs.length === 0 ? (
          <p className="tl-note">No persisted runs yet.</p>
        ) : (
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
                        {run.createdAt.replace("T", " ").slice(0, 19)}
                        {run.idempotencyKey ? ` · key:${run.idempotencyKey}` : ""}
                      </span>
                    </div>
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
                  {run.errorSummary ? (
                    <p className="tl-error" role="alert">
                      {run.errorSummary}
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
                            <span className="tl-conn__meta rai-mono">#{st.attempt}</span>
                          ) : null}
                          <Badge tone={stTone.tone} dot>
                            {stTone.label}
                          </Badge>
                          {st.error ? <span className="tl-error">{st.error}</span> : null}
                        </li>
                      );
                    })}
                  </ol>
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </Modal>
  );
}
