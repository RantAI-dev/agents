import type { KbDto, McpServerDto, PipelineDto, PipelineRunDto } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, Switch } from "@rantai/ui";
import { useEffect, useMemo, useState } from "react";
import { type OwnershipScope, filterByOwnership } from "../../components/OwnershipTabs";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import { PipelineRunHistoryModal } from "./PipelineRunHistoryModal";
import {
  MAX_STEPS,
  type PipelineDraft,
  type StepDraft,
  addStep,
  approveAndResumePipelineRun,
  draftFromPipeline,
  emptyPipelineDraft,
  pipelineSteps,
  removePipeline,
  removeStep,
  runTone,
  savePipeline,
  startRun,
  updatePipelineDef,
  updateStep,
} from "./tools";

interface ToolOption {
  key: string;
  label: string;
  toolName: string;
  serverId?: string;
  toolId?: string;
}

function buildToolOptions(servers: readonly McpServerDto[]): ToolOption[] {
  const opts: ToolOption[] = [
    { key: "builtin:echo", label: "Built-in · echo", toolName: "echo" },
    { key: "builtin:kb_search", label: "Built-in · kb_search", toolName: "kb_search" },
  ];
  for (const s of servers) {
    if (!s.isEnabled) continue;
    for (const t of s.tools) {
      if (t.approvalPolicy === "disabled" || t.catalogState === "removed") continue;
      opts.push({
        key: `mcp:${s.id}:${t.id}`,
        label: `${s.name} · ${t.toolName}`,
        toolName: `mcp:${t.toolName}`,
        serverId: s.id,
        toolId: t.id,
      });
    }
  }
  return opts;
}

function stepOptionKey(step: StepDraft, options: readonly ToolOption[]): string {
  if (step.toolId) {
    const found = options.find((o) => o.toolId === step.toolId);
    if (found) return found.key;
  }
  const byName = options.find((o) => o.toolName === step.toolName);
  return byName ? byName.key : "custom";
}

export function PipelineBuilder({
  busy,
  initialDraft,
  submitLabel = "Create pipeline",
  servers = [],
  kbs = [],
  onSave,
  onCancel,
}: {
  busy: boolean;
  initialDraft?: PipelineDraft;
  submitLabel?: string;
  servers?: readonly McpServerDto[];
  kbs?: readonly KbDto[];
  onSave: (draft: PipelineDraft) => Promise<boolean>;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<PipelineDraft>(() => initialDraft ?? emptyPipelineDraft());
  const toolOptions = useMemo(() => buildToolOptions(servers), [servers]);

  const selectTool = (index: number, key: string) => {
    const picked = toolOptions.find((o) => o.key === key);
    if (!picked) return;
    setDraft((cur) => ({
      ...cur,
      steps: cur.steps.map((s, i) => {
        if (i !== index) return s;
        const next: StepDraft = {
          name: s.name,
          toolName: picked.toolName,
          requiresApproval: s.requiresApproval,
          ...(picked.serverId ? { serverId: picked.serverId } : {}),
          ...(picked.toolId ? { toolId: picked.toolId } : {}),
          ...(picked.toolName === "kb_search" && s.kbIds ? { kbIds: s.kbIds } : {}),
          ...(s.inputMapping ? { inputMapping: s.inputMapping } : {}),
        };
        return next;
      }),
    }));
  };

  const toggleKb = (index: number, kbId: string, on: boolean) => {
    setDraft((cur) => {
      const existing = cur.steps[index]?.kbIds ?? [];
      const nextIds = on ? [...new Set([...existing, kbId])] : existing.filter((id) => id !== kbId);
      return updateStep(cur, index, nextIds.length > 0 ? { kbIds: nextIds } : { kbIds: [] });
    });
  };

  return (
    <form
      className="cmodal"
      aria-label={submitLabel}
      onSubmit={(event) => {
        event.preventDefault();
        void onSave(draft).then((ok) => {
          if (ok && !initialDraft) setDraft(emptyPipelineDraft());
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
        {draft.steps.map((s, i) => {
          const pickedKey = stepOptionKey(s, toolOptions);
          return (
            <li key={`step-${i.toString()}`} className="tl-step-card">
              <div className="tl-step">
                <span className="tl-step__n">{i + 1}</span>
                <input
                  className="field__input"
                  aria-label={`Step ${i + 1} name`}
                  value={s.name}
                  onChange={(e) => setDraft(updateStep(draft, i, { name: e.target.value }))}
                />
                <select
                  className="field__input rai-mono"
                  aria-label={`Step ${i + 1} tool`}
                  value={pickedKey}
                  onChange={(e) => {
                    if (e.target.value === "custom") {
                      setDraft(updateStep(draft, i, { toolName: "" }));
                    } else {
                      selectTool(i, e.target.value);
                    }
                  }}
                >
                  {toolOptions.map((o) => (
                    <option key={o.key} value={o.key}>
                      {o.label}
                    </option>
                  ))}
                  <option value="custom">Custom tool name…</option>
                </select>
                <span className="tl-step__approval">
                  <span className="tl-pin__label">Needs approval</span>
                  <Switch
                    checked={s.requiresApproval}
                    label={`Step ${i + 1} requires approval`}
                    onCheckedChange={(on) =>
                      setDraft(updateStep(draft, i, { requiresApproval: on }))
                    }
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
              </div>
              {pickedKey === "custom" ? (
                <input
                  className="field__input rai-mono"
                  aria-label={`Step ${i + 1} custom tool name`}
                  placeholder="echo or mcp:tool_name"
                  value={s.toolName}
                  onChange={(e) => setDraft(updateStep(draft, i, { toolName: e.target.value }))}
                />
              ) : null}
              {s.toolName === "kb_search" && kbs.length > 0 ? (
                <fieldset className="tl-kb-scope">
                  <legend className="tl-pin__label">
                    KB scope (leave unchecked to use caller&apos;s visible scope)
                  </legend>
                  <div className="tl-kb-scope__list">
                    {kbs.map((kb) => {
                      const checked = s.kbIds?.includes(kb.id) ?? false;
                      return (
                        <label key={kb.id} className="tl-kb-chip">
                          <input
                            type="checkbox"
                            checked={checked}
                            onChange={(e) => toggleKb(i, kb.id, e.target.checked)}
                          />
                          <span>{kb.name}</span>
                        </label>
                      );
                    })}
                  </div>
                </fieldset>
              ) : null}
              <details className="tl-play__schema">
                <summary>Optional input mapping (JSON)</summary>
                <input
                  className="field__input rai-mono"
                  aria-label={`Step ${i + 1} input mapping JSON`}
                  placeholder='{"query": "{{input}}"}'
                  value={s.inputMapping ?? ""}
                  onChange={(e) => setDraft(updateStep(draft, i, { inputMapping: e.target.value }))}
                />
              </details>
            </li>
          );
        })}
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
            {submitLabel}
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
  const gated = pipeline.steps
    .map((s, i) => (s.requiresApproval ? (s.index ?? i) : null))
    .filter((i): i is number => i !== null);
  const overall = run ? runTone(run.status) : null;
  const canResume = run?.status === "awaiting_approval";
  const canCancel = run?.status === "pending" || run?.status === "awaiting_approval";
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
        <Button size="sm" variant="secondary" disabled={busy} onClick={() => onRun([])}>
          Run pipeline
        </Button>
        {gated.length > 0 ? (
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => onRun(gated)}>
            Run with approvals
          </Button>
        ) : null}
        {onHistory ? (
          <Button size="sm" variant="ghost" disabled={busy} onClick={onHistory}>
            History
          </Button>
        ) : null}
        {onEdit ? (
          <Button size="sm" variant="ghost" disabled={busy} onClick={onEdit}>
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
              {state?.attempt ? (
                <span className="tl-conn__meta rai-mono">#{state.attempt}</span>
              ) : null}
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
}: {
  api: RantaiApi;
  ownershipScope?: OwnershipScope;
  defaultBuilding?: boolean;
}) {
  const [resource] = useResource(() => api.listPipelines(), api);
  const [serversRes] = useResource(() => api.listMcpServers(), api);
  const [kbsRes] = useResource(() => api.listKbs(), api);
  const [pipelines, setPipelines] = useState<PipelineDto[] | null>(null);
  const [runs, setRuns] = useState<Record<string, PipelineRunDto>>({});
  const [building, setBuilding] = useState(defaultBuilding);
  const [editing, setEditing] = useState<PipelineDto | null>(null);
  const [historyOf, setHistoryOf] = useState<PipelineDto | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (resource.kind === "ready") setPipelines(resource.data.data);
  }, [resource]);

  const list = pipelines ?? [];
  const servers = serversRes.kind === "ready" ? serversRes.data.data : [];
  const kbs = kbsRes.kind === "ready" ? kbsRes.data.data : [];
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
          servers={servers}
          kbs={kbs}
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
      <Modal
        open={editing !== null}
        onClose={() => setEditing(null)}
        title={
          editing ? `Edit ${editing.name} (publishes v${editing.version + 1})` : "Edit pipeline"
        }
      >
        {editing ? (
          <PipelineBuilder
            busy={busy}
            initialDraft={draftFromPipeline(editing)}
            submitLabel={`Publish v${editing.version + 1}`}
            servers={servers}
            kbs={kbs}
            onCancel={() => setEditing(null)}
            onSave={async (draft) => {
              let ok = false;
              await guard(async () => {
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
            onResume={(run) =>
              void guard(async () => {
                const next = await approveAndResumePipelineRun(api, run);
                setRuns((cur) => ({ ...cur, [p.id]: next }));
              })
            }
            onCancelRun={(run) =>
              void guard(async () => {
                const next = await api.cancelPipelineRun(run.id);
                setRuns((cur) => ({ ...cur, [p.id]: next }));
              })
            }
            onEdit={() => setEditing(p)}
            onHistory={() => setHistoryOf(p)}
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
