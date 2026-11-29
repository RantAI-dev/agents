import type { PipelineDto, PipelineRunDto } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import { type OwnershipScope, filterByOwnership } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import {
  MAX_STEPS,
  type PipelineDraft,
  addStep,
  emptyPipelineDraft,
  pipelineSteps,
  removePipeline,
  removeStep,
  runTone,
  savePipeline,
  startRun,
  updateStep,
} from "./tools";

export function PipelineBuilder({
  busy,
  onSave,
  onCancel,
}: {
  busy: boolean;
  onSave: (draft: PipelineDraft) => Promise<boolean>;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<PipelineDraft>(emptyPipelineDraft);
  return (
    <form
      className="cmodal"
      aria-label="New pipeline"
      onSubmit={(event) => {
        event.preventDefault();
        void onSave(draft).then((ok) => {
          if (ok) setDraft(emptyPipelineDraft());
        });
      }}
    >
      <div className="cmodal__grid2">
        <label className="cmodal__field">
          <span>Name</span>
          <input
            className="cmodal__input"
            value={draft.name}
            placeholder="Invoice triage"
            onChange={(e) => setDraft({ ...draft, name: e.target.value })}
          />
        </label>
        <label className="cmodal__field">
          <span>Description</span>
          <input
            className="cmodal__input"
            value={draft.description}
            placeholder="Optional"
            onChange={(e) => setDraft({ ...draft, description: e.target.value })}
          />
        </label>
      </div>
      <ol className="tl-steps">
        {draft.steps.map((s, i) => (
          <li key={`step-${i.toString()}`} className="tl-step">
            <span className="tl-step__n">{i + 1}</span>
            <input
              className="field__input"
              aria-label={`Step ${i + 1} name`}
              value={s.name}
              onChange={(e) => setDraft(updateStep(draft, i, { name: e.target.value }))}
            />
            <input
              className="field__input rai-mono"
              aria-label={`Step ${i + 1} tool`}
              value={s.toolName}
              placeholder="echo"
              onChange={(e) => setDraft(updateStep(draft, i, { toolName: e.target.value }))}
            />
            <span className="tl-step__approval">
              <span className="tl-pin__label">Needs approval</span>
              <Switch
                checked={s.requiresApproval}
                label={`Step ${i + 1} requires approval`}
                onCheckedChange={(on) => setDraft(updateStep(draft, i, { requiresApproval: on }))}
              />
            </span>
            <Button
              size="sm"
              variant="ghost"
              iconOnly
              disabled={draft.steps.length <= 1}
              aria-label={`Remove step ${i + 1}`}
              icon={<Icon name="x" size={14} />}
              onClick={() => setDraft(removeStep(draft, i))}
            />
          </li>
        ))}
      </ol>
      <div className="tl-form__actions tl-form__actions--split">
        <Button
          size="sm"
          variant="ghost"
          icon={<Icon name="plus" size={14} />}
          disabled={draft.steps.length >= MAX_STEPS}
          onClick={() => setDraft(addStep(draft))}
        >
          Add step ({draft.steps.length}/{MAX_STEPS})
        </Button>
        <span className="tl-form__actions">
          <Button size="sm" variant="ghost" onClick={onCancel}>
            Cancel
          </Button>
          <Button
            size="sm"
            variant="primary"
            type="submit"
            disabled={busy || pipelineSteps(draft) === null}
          >
            Create pipeline
          </Button>
        </span>
      </div>
    </form>
  );
}

export interface PipelineCardProps {
  pipeline: PipelineDto;
  run: PipelineRunDto | null;
  busy: boolean;
  onRun: (approved: number[]) => void;
  onDelete: () => void;
}

export function PipelineCard({ pipeline, run, busy, onRun, onDelete }: PipelineCardProps) {
  const gated = pipeline.steps
    .map((s, i) => (s.requiresApproval ? (s.index ?? i) : null))
    .filter((i): i is number => i !== null);
  const overall = run ? runTone(run.status) : null;
  return (
    <li className="tl-card">
      <div className="tl-card__head">
        <span className="tl-tile" aria-hidden="true">
          <Icon name="zap" size={15} />
        </span>
        <div className="tl-card__meta">
          <span className="tl-card__name">{pipeline.name}</span>
          <span className="tl-card__sub">
            {pipeline.steps.length} {pipeline.steps.length === 1 ? "step" : "steps"} · v
            {pipeline.version}
          </span>
        </div>
        {overall ? (
          <Badge tone={overall.tone} dot>
            {overall.label}
          </Badge>
        ) : null}
        <Button size="sm" variant="secondary" disabled={busy} onClick={() => onRun([])}>
          Run pipeline
        </Button>
        {gated.length > 0 ? (
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => onRun(gated)}>
            Run with approvals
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
      <ol className="tl-run">
        {pipeline.steps.map((s, i) => {
          const index = s.index ?? i;
          const state = run?.stepStates.find((st) => st.index === index);
          const tone = state ? runTone(state.status) : null;
          return (
            <li key={`${pipeline.id}-${index}`} className="tl-run__step">
              <span className="tl-step__n">{i + 1}</span>
              <span className="tl-run__name">{s.name}</span>
              <span className="tl-run__tool rai-mono">{s.toolName}</span>
              {s.requiresApproval ? <Badge>Approval</Badge> : null}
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

/** Agent pipelines (1–4 tool steps): build, run with live persisted step states, delete. */
export function PipelinesPanel({
  api,
  ownershipScope = "all",
  defaultBuilding = false,
}: {
  api: RantaiApi;
  ownershipScope?: OwnershipScope;
  defaultBuilding?: boolean;
}) {
  const [resource] = useResource(() => api.listPipelines(), api);
  const [pipelines, setPipelines] = useState<PipelineDto[] | null>(null);
  const [runs, setRuns] = useState<Record<string, PipelineRunDto>>({});
  const [building, setBuilding] = useState(defaultBuilding);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (resource.kind === "ready") setPipelines(resource.data.data);
  }, [resource]);

  const list = pipelines ?? [];
  const shown = filterByOwnership(list, ownershipScope);
  const guard = async (change: () => Promise<void>) => {
    setBusy(true);
    try {
      await change();
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="tl-section" aria-label="Pipelines">
      <div className="tl-section__head">
        <span className="tl-eyebrow">Pipelines</span>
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
          busy={busy}
          onCancel={() => setBuilding(false)}
          onSave={async (draft) => {
            let ok = false;
            await guard(async () => {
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
      {error ? (
        <p className="tl-error" role="alert">
          {error}
        </p>
      ) : null}
      {resource.kind === "loading" ? <p className="tl-note">Loading pipelines…</p> : null}
      {resource.kind === "error" ? <p className="tl-note">{failureCopy(resource.reason)}</p> : null}
      {resource.kind === "ready" && list.length === 0 ? (
        <p className="tl-note">No pipelines yet.</p>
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
            busy={busy}
            onRun={(approved) =>
              void guard(async () => {
                const run = await startRun(api, p.id, approved);
                setRuns((cur) => ({ ...cur, [p.id]: run }));
              })
            }
            onDelete={() =>
              void guard(async () => {
                setPipelines(await removePipeline(api, list, p.id));
              })
            }
          />
        ))}
      </ul>
    </section>
  );
}
