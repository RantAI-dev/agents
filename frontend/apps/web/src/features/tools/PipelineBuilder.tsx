import type { KbDto, McpServerDto } from "@rantai/api-client";
import { Button, Icon, SelectMenu, Switch } from "@rantai/ui";
import { useMemo, useState } from "react";
import {
  MAX_STEPS,
  type PipelineDraft,
  type StepDraft,
  addStep,
  emptyPipelineDraft,
  moveStep,
  pipelineDraftError,
  pipelineSteps,
  removeStep,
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

/** Multi-step pipeline form with SelectMenu tool picker, reordering, KB scoping, and mapping chips. */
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
  const [attempted, setAttempted] = useState(false);
  const toolOptions = useMemo(() => buildToolOptions(servers), [servers]);
  const menuOptions = useMemo(
    () => [
      ...toolOptions.map((o) => ({ value: o.key, label: o.label })),
      { value: "custom", label: "Custom tool name…" },
    ],
    [toolOptions],
  );
  const draftError = pipelineDraftError(draft);

  const selectTool = (index: number, key: string) => {
    if (key === "custom") {
      setDraft((cur) => updateStep(cur, index, { toolName: "" }));
      return;
    }
    const picked = toolOptions.find((o) => o.key === key);
    if (!picked) return;
    setDraft((cur) => ({
      ...cur,
      steps: cur.steps.map((s, i) => {
        if (i !== index) return s;
        const next: StepDraft = {
          ...(s.clientId ? { clientId: s.clientId } : {}),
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
      return updateStep(cur, index, { kbIds: nextIds });
    });
  };

  return (
    <form
      className="cmodal"
      aria-label={submitLabel}
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        setAttempted(true);
        if (pipelineSteps(draft) === null) return;
        void onSave(draft).then((ok) => {
          if (ok && !initialDraft) {
            setDraft(emptyPipelineDraft());
            setAttempted(false);
          }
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
            <li key={s.clientId ?? `step-${i.toString()}`} className="tl-step-card">
              <div className="tl-step">
                <span className="tl-step__n">{i + 1}</span>
                <input
                  className="cmodal__input"
                  aria-label={`Step ${i + 1} name`}
                  placeholder="Step name"
                  value={s.name}
                  onChange={(e) => setDraft(updateStep(draft, i, { name: e.target.value }))}
                />
                <SelectMenu
                  ariaLabel={`Step ${i + 1} tool`}
                  value={pickedKey}
                  options={menuOptions}
                  onChange={(val) => selectTool(i, val)}
                />
                <span className="tl-step__approval">
                  <span className="tl-pin__label">Approval</span>
                  <Switch
                    checked={s.requiresApproval}
                    label={`Step ${i + 1} requires approval`}
                    onCheckedChange={(on) =>
                      setDraft(updateStep(draft, i, { requiresApproval: on }))
                    }
                  />
                </span>
                <span className="tl-step__order">
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    disabled={i === 0}
                    aria-label={`Move step ${i + 1} up`}
                    icon={<Icon name="arrow-up" size={13} />}
                    onClick={() => setDraft(moveStep(draft, i, -1))}
                  />
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    disabled={i === draft.steps.length - 1}
                    aria-label={`Move step ${i + 1} down`}
                    icon={<Icon name="chevron-down" size={13} />}
                    onClick={() => setDraft(moveStep(draft, i, 1))}
                  />
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    disabled={draft.steps.length <= 1}
                    aria-label={`Remove step ${i + 1}`}
                    icon={<Icon name="x" size={14} />}
                    onClick={() => setDraft(removeStep(draft, i))}
                  />
                </span>
              </div>
              {pickedKey === "custom" ? (
                <input
                  className="cmodal__input rai-mono"
                  spellCheck={false}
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
              <details className="tl-disclosure">
                <summary>Optional input mapping (JSON)</summary>
                <div className="tl-disclosure__body">
                  <div className="tl-chips">
                    <Button
                      size="sm"
                      variant="ghost"
                      onClick={() =>
                        setDraft(updateStep(draft, i, { inputMapping: '{"query": "{{input}}"}' }))
                      }
                    >
                      Insert {"{{input}}"}
                    </Button>
                    {i > 0 ? (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() =>
                          setDraft(updateStep(draft, i, { inputMapping: '{"input": "{{prev}}"}' }))
                        }
                      >
                        Insert {"{{prev}}"}
                      </Button>
                    ) : null}
                  </div>
                  <input
                    className="cmodal__input rai-mono"
                    spellCheck={false}
                    aria-label={`Step ${i + 1} input mapping JSON`}
                    placeholder='{"query": "{{input}}"}'
                    value={s.inputMapping ?? ""}
                    onChange={(e) =>
                      setDraft(updateStep(draft, i, { inputMapping: e.target.value }))
                    }
                  />
                </div>
              </details>
            </li>
          );
        })}
      </ol>
      {attempted && draftError ? (
        <p className="tl-error" role="alert">
          {draftError}
        </p>
      ) : null}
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
          <Button size="sm" variant="primary" type="submit" disabled={busy}>
            {submitLabel}
          </Button>
        </span>
      </div>
    </form>
  );
}
