import type { McpServerDto, PipelineDto, PipelineRunDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, Icon, Modal } from "@rantai/ui";
import { useEffect, useState } from "react";
import { type OwnershipScope, filterByOwnership } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import { PipelineBuilder } from "./PipelineBuilder";
import { PipelineRunHistoryModal } from "./PipelineRunHistoryModal";
import {
  approveAndResumePipelineRun,
  draftFromPipeline,
  removePipeline,
  runTone,
  savePipeline,
  startRun,
  updatePipelineDef,
} from "./tools";

export { PipelineBuilder };

export interface PipelineCardProps {
  pipeline: PipelineDto;
  run: PipelineRunDto | null;
  busy: boolean;
  onRun: (approved: number[]) => void;
  onResume?: (run: PipelineRunDto) => void;
  onCancelRun?: (run: PipelineRunDto) => void;
  onEdit?: () => void;
  onHistory?: () => void;
  onDelete: () => void;
}

export function PipelineCard({
  pipeline,
  run,
  busy,
  onRun,
  onResume,
  onCancelRun,
  onEdit,
  onHistory,
  onDelete,
}: PipelineCardProps) {
  const overall = run ? runTone(run.status) : null;
  const canResume = run?.status === "awaiting_approval";
  const canCancel = run?.status === "pending" || run?.status === "awaiting_approval";
  return (
    <li className="tl-card">
      <div className="tl-card__head">
        <div className="tl-card__id">
          <span className="tl-tile" aria-hidden="true">
            <Icon name="zap" size={15} />
          </span>
          <div className="tl-card__meta">
            <span className="tl-card__name">{pipeline.name}</span>
            <span className="tl-card__sub">
              {pipeline.steps.length} {pipeline.steps.length === 1 ? "step" : "steps"} · v
              {pipeline.version}
              {pipeline.description ? ` · ${pipeline.description}` : ""}
            </span>
          </div>
        </div>
        <div className="tl-card__actions">
          {overall ? (
            <Badge tone={overall.tone} dot>
              {overall.label}
            </Badge>
          ) : null}
          {canResume && run && onResume ? (
            <Button size="sm" variant="primary" disabled={busy} onClick={() => onResume(run)}>
              Approve &amp; Resume
            </Button>
          ) : null}
          {canCancel && run && onCancelRun ? (
            <Button size="sm" variant="ghost" disabled={busy} onClick={() => onCancelRun(run)}>
              Cancel run
            </Button>
          ) : null}
          <Button
            size="sm"
            variant={canResume ? "secondary" : "primary"}
            disabled={busy}
            aria-label={`Run ${pipeline.name}`}
            onClick={() => onRun([])}
          >
            Run pipeline
          </Button>
          {onHistory ? (
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              aria-label={`History for ${pipeline.name}`}
              onClick={onHistory}
            >
              History
            </Button>
          ) : null}
          {onEdit ? (
            <Button
              size="sm"
              variant="ghost"
              disabled={busy}
              aria-label={`Edit ${pipeline.name}`}
              onClick={onEdit}
            >
              Edit
            </Button>
          ) : null}
          <Button
            size="sm"
            variant="ghost"
            disabled={busy}
            aria-label={`Delete ${pipeline.name}`}
            onClick={onDelete}
          >
            Delete
          </Button>
        </div>
      </div>
      {run?.errorSummary ? (
        <p className="tl-error" role="alert">
          {run.errorSummary}
        </p>
      ) : null}
      <ol className="tl-run">
        {pipeline.steps.map((s, i) => {
          const index = s.index ?? i;
          const state = run?.stepStates.find((st) => st.index === index);
          const tone = state ? runTone(state.status) : null;
          return (
            <li key={`${pipeline.id}-${index}`} className="tl-run__step">
              <span className="tl-step__n">{i + 1}</span>
              <span className="tl-run__name">{s.name}</span>
              <span className="tl-run__tool rai-mono">
                {s.toolName}
                {s.toolId ? " (pinned)" : ""}
              </span>
              {s.kbIds && s.kbIds.length > 0 ? (
                <Badge tone="neutral">{s.kbIds.length} KB</Badge>
              ) : null}
              {s.requiresApproval ? <Badge>Approval</Badge> : null}
              {state?.attempt ? <span className="tl-note rai-mono">#{state.attempt}</span> : null}
              {tone ? (
                <Badge tone={tone.tone} dot data-status={state?.status}>
                  {tone.label}
                </Badge>
              ) : null}
            </li>
          );
        })}
      </ol>
    </li>
  );
}

/** Versioned, durable pipelines (1–4 steps): pinned MCP tools, KB scope, run history & resume. */
export function PipelinesPanel({
  api,
  ownershipScope = "all",
  defaultBuilding = false,
  sharedServers,
}: {
  api: RantaiApi;
  ownershipScope?: OwnershipScope;
  defaultBuilding?: boolean;
  sharedServers?: readonly McpServerDto[];
}) {
  const [resource, reloadPipelines] = useResource(() => api.listPipelines(), api);
  const [localServersRes] = useResource(
    (skip: boolean) =>
      skip ? Promise.resolve({ data: [] as McpServerDto[] }) : api.listMcpServers(),
    Boolean(sharedServers),
  );
  const [kbsRes] = useResource(() => api.listKbs(), api);
  const [pipelines, setPipelines] = useState<PipelineDto[] | null>(null);
  const [runs, setRuns] = useState<Record<string, PipelineRunDto>>({});
  const [building, setBuilding] = useState(defaultBuilding);
  const [editing, setEditing] = useState<PipelineDto | null>(null);
  const [deleting, setDeleting] = useState<PipelineDto | null>(null);
  const [historyOf, setHistoryOf] = useState<PipelineDto | null>(null);
  const [busyIds, setBusyIds] = useState<ReadonlySet<string>>(() => new Set());
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (resource.kind === "ready") setPipelines(resource.data.data);
  }, [resource]);

  useEffect(() => {
    if (!pipelines || pipelines.length === 0) return;
    let cancelled = false;
    void Promise.allSettled(
      pipelines.map(async (p) => {
        const page = await api.listPipelineRuns(p.id);
        const latest = page.data[0];
        return latest ? ([p.id, latest] as const) : null;
      }),
    ).then((results) => {
      if (cancelled) return;
      setRuns((prev) => {
        const next = { ...prev };
        for (const r of results) {
          if (r.status === "fulfilled" && r.value && !next[r.value[0]]) {
            next[r.value[0]] = r.value[1];
          }
        }
        return next;
      });
    });
    return () => {
      cancelled = true;
    };
  }, [api, pipelines]);

  const list = pipelines ?? [];
  const servers =
    sharedServers ?? (localServersRes.kind === "ready" ? localServersRes.data.data : []);
  const kbs = kbsRes.kind === "ready" ? kbsRes.data.data : [];
  const shown = filterByOwnership(list, ownershipScope);

  const guard = async (key: string, change: () => Promise<void>) => {
    setBusyIds((prev) => new Set(prev).add(key));
    try {
      await change();
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusyIds((prev) => {
        const next = new Set(prev);
        next.delete(key);
        return next;
      });
    }
  };

  return (
    <section className="tl-section" aria-label="Pipelines">
      <div className="tl-section__head">
        <h2 className="tl-heading">Pipelines ({shown.length})</h2>
        <Button
          size="sm"
          variant="primary"
          icon={<Icon name="plus" size={14} />}
          onClick={() => setBuilding(true)}
        >
          New pipeline
        </Button>
      </div>
      <Modal open={building} onClose={() => setBuilding(false)} title="New pipeline">
        <PipelineBuilder
          busy={busyIds.has("__create__")}
          servers={servers}
          kbs={kbs}
          onCancel={() => setBuilding(false)}
          onSave={async (draft) => {
            let ok = false;
            await guard("__create__", async () => {
              const next = await savePipeline(api, list, draft);
              if (next) {
                setPipelines(next);
                setBuilding(false);
                ok = true;
              }
            });
            return ok;
          }}
        />
      </Modal>
      <Modal
        open={editing !== null}
        onClose={() => setEditing(null)}
        title={
          editing ? `Edit ${editing.name} (publishes v${editing.version + 1})` : "Edit pipeline"
        }
      >
        {editing ? (
          <PipelineBuilder
            busy={busyIds.has(editing.id)}
            initialDraft={draftFromPipeline(editing)}
            submitLabel={`Publish v${editing.version + 1}`}
            servers={servers}
            kbs={kbs}
            onCancel={() => setEditing(null)}
            onSave={async (draft) => {
              let ok = false;
              await guard(editing.id, async () => {
                const next = await updatePipelineDef(api, list, editing.id, draft);
                if (next) {
                  setPipelines(next);
                  setEditing(null);
                  ok = true;
                }
              });
              return ok;
            }}
          />
        ) : null}
      </Modal>
      <Modal open={deleting !== null} onClose={() => setDeleting(null)} title="Delete pipeline?">
        <p className="tl-confirm">
          <b>{deleting?.name}</b> and its definition will be permanently removed.
        </p>
        <div className="tl-form__actions">
          <Button size="sm" variant="ghost" onClick={() => setDeleting(null)}>
            Cancel
          </Button>
          <Button
            size="sm"
            variant="danger"
            disabled={deleting ? busyIds.has(deleting.id) : false}
            onClick={() => {
              const target = deleting;
              if (!target) return;
              void guard(target.id, async () => {
                setPipelines(await removePipeline(api, list, target.id));
                setDeleting(null);
              });
            }}
          >
            {deleting && busyIds.has(deleting.id) ? "Deleting…" : "Delete pipeline"}
          </Button>
        </div>
      </Modal>
      {historyOf ? (
        <PipelineRunHistoryModal
          api={api}
          pipeline={historyOf}
          onClose={() => setHistoryOf(null)}
          onRunUpdated={(next) => setRuns((cur) => ({ ...cur, [historyOf.id]: next }))}
        />
      ) : null}
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}
      {resource.kind === "loading" && list.length === 0 ? (
        <div className="tl-cards" aria-busy="true" aria-label="Loading pipelines">
          <div className="tl-skel" />
          <div className="tl-skel" />
        </div>
      ) : null}
      {resource.kind === "error" ? (
        <div className="tl-banner tl-banner--err" role="alert">
          <span>{failureCopy(resource.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reloadPipelines}>
            Retry
          </Button>
        </div>
      ) : null}
      {resource.kind === "ready" && list.length === 0 ? (
        <EmptyState
          icon="zap"
          title="No pipelines yet"
          description="Compose up to four durable steps across built-in tools and pinned MCP actions with human-in-the-loop approvals."
          action={
            <Button size="sm" variant="primary" onClick={() => setBuilding(true)}>
              New pipeline
            </Button>
          }
        />
      ) : null}
      {list.length > 0 && shown.length === 0 ? (
        <p className="tl-note">No pipelines in this view.</p>
      ) : null}
      <ul className="tl-cards">
        {shown.map((p) => (
          <PipelineCard
            key={p.id}
            pipeline={p}
            run={runs[p.id] ?? null}
            busy={busyIds.has(p.id)}
            onRun={(approved) =>
              void guard(p.id, async () => {
                const run = await startRun(api, p.id, approved);
                setRuns((cur) => ({ ...cur, [p.id]: run }));
              })
            }
            onResume={(run) =>
              void guard(p.id, async () => {
                const next = await approveAndResumePipelineRun(api, run);
                setRuns((cur) => ({ ...cur, [p.id]: next }));
              })
            }
            onCancelRun={(run) =>
              void guard(p.id, async () => {
                const next = await api.cancelPipelineRun(run.id);
                setRuns((cur) => ({ ...cur, [p.id]: next }));
              })
            }
            onEdit={() => setEditing(p)}
            onHistory={() => setHistoryOf(p)}
            onDelete={() => setDeleting(p)}
          />
        ))}
      </ul>
    </section>
  );
}
