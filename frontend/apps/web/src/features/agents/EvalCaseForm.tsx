import type { AgentEvalCaseDto, EvalHistoryTurnDto, RantaiApi } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { type FormEvent, useEffect, useId, useRef, useState } from "react";
import { failureOf } from "../../lib/resource";
import {
  type CasePrefill,
  MAX_CASE_NAME,
  MAX_CASE_PROMPT,
  MAX_CRITERIA,
  MAX_CRITERION_CHARS,
  MAX_REFERENCE_CHARS,
  parseCriteria,
  splitCsv,
} from "./evalModel";

export type CaseFormMode =
  | { kind: "create" }
  | { kind: "edit"; testCase: AgentEvalCaseDto }
  | { kind: "prefill"; prefill: CasePrefill };

export interface EvalCaseFormProps {
  api: RantaiApi;
  agentId: string;
  mode: CaseFormMode;
  onSaved: (saved: AgentEvalCaseDto) => void;
  onCancel: () => void;
}

const CRITERIA_PLACEHOLDER =
  "Gives the opening hours for the branch asked about\nDoesn't promise a discount";

interface Fields {
  name: string;
  prompt: string;
  criteria: string;
  reference: string;
  expected: string;
  forbidden: string;
  tools: string;
  sameTools: boolean;
}

function initialFields(mode: CaseFormMode): Fields {
  if (mode.kind === "edit") {
    const c = mode.testCase;
    return {
      name: c.name,
      prompt: c.prompt,
      criteria: c.criteria.join("\n"),
      reference: c.referenceAnswer ?? "",
      expected: c.expectedContains.join(", "),
      forbidden: c.forbiddenContains.join(", "),
      tools: c.expectedTools.join(", "),
      sameTools: false,
    };
  }
  if (mode.kind === "prefill") {
    const p = mode.prefill;
    return {
      name: p.name,
      prompt: p.prompt,
      criteria: "",
      reference: p.referenceAnswer,
      expected: "",
      forbidden: "",
      tools: "",
      sameTools: false,
    };
  }
  return {
    name: "",
    prompt: "",
    criteria: "",
    reference: "",
    expected: "",
    forbidden: "",
    tools: "",
    sameTools: false,
  };
}

/** The first problem that stops a save, worded for the field it concerns. */
export function caseFormProblem(f: Fields, prefillTools: readonly string[]): string | null {
  if (!f.name.trim()) return "Give the test case a name.";
  if (!f.prompt.trim()) return "Add the question to ask.";
  const criteria = parseCriteria(f.criteria);
  if (criteria.length > MAX_CRITERIA) return `Keep it to ${MAX_CRITERIA} lines or fewer.`;
  if (criteria.some((c) => c.length > MAX_CRITERION_CHARS)) {
    return `Keep each line under ${MAX_CRITERION_CHARS} characters.`;
  }
  const tools = f.sameTools ? prefillTools.length : splitCsv(f.tools).length;
  const checks =
    criteria.length + splitCsv(f.expected).length + splitCsv(f.forbidden).length + tools;
  if (checks === 0) return "Describe what a good answer does, or add an advanced check.";
  return null;
}

/** Create, edit, or save-from-Test form for one test case. */
export function EvalCaseForm({ api, agentId, mode, onSaved, onCancel }: EvalCaseFormProps) {
  const [f, setF] = useState<Fields>(() => initialFields(mode));
  const [busy, setBusy] = useState(false);
  const [tried, setTried] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const ids = useId();
  const criteriaRef = useRef<HTMLTextAreaElement>(null);
  // Saving from the Test panel lands on the criteria: question and reply are already filled in.
  useEffect(() => {
    if (mode.kind === "prefill") criteriaRef.current?.focus();
  }, [mode.kind]);
  const prefill = mode.kind === "prefill" ? mode.prefill : null;
  const history: EvalHistoryTurnDto[] =
    mode.kind === "edit" ? mode.testCase.history : (prefill?.history ?? []);
  const prefillTools = prefill?.tools ?? [];
  const problem = caseFormProblem(f, prefillTools);
  const set = (patch: Partial<Fields>) => setF((prev) => ({ ...prev, ...patch }));
  const hasAdvanced = Boolean(f.expected || f.forbidden || f.tools);

  const submit = async (e: FormEvent) => {
    e.preventDefault();
    setTried(true);
    if (problem || busy) return;
    setBusy(true);
    setError(null);
    const expectedTools = f.sameTools ? prefillTools : splitCsv(f.tools);
    const body = {
      name: f.name.trim(),
      prompt: f.prompt.trim(),
      criteria: parseCriteria(f.criteria),
      expectedContains: splitCsv(f.expected),
      forbiddenContains: splitCsv(f.forbidden),
      expectedTools,
    };
    const reference = f.reference.trim();
    try {
      const saved =
        mode.kind === "edit"
          ? await api.updateAgentEvalCase(agentId, mode.testCase.id, {
              ...body,
              referenceAnswer: reference || null,
            })
          : await api.createAgentEvalCase(agentId, {
              ...body,
              history,
              source: prefill ? "test_panel" : "manual",
              ...(reference ? { referenceAnswer: reference } : {}),
            });
      onSaved(saved);
    } catch (err) {
      setError(failureOf(err).message);
      setBusy(false);
    }
  };

  const label = mode.kind === "edit" ? `Edit ${mode.testCase.name}` : "New test case";
  return (
    <form className="ag-eval-form" aria-label={label} onSubmit={(e) => void submit(e)} noValidate>
      <label className="ag-field">
        <span>Name</span>
        <input
          value={f.name}
          maxLength={MAX_CASE_NAME}
          placeholder="e.g. Opening hours for Bandung"
          onChange={(e) => set({ name: e.target.value })}
        />
      </label>
      <label className="ag-field">
        <span>Question</span>
        <textarea
          rows={2}
          value={f.prompt}
          maxLength={MAX_CASE_PROMPT}
          placeholder="Jam buka cabang Bandung kapan?"
          onChange={(e) => set({ prompt: e.target.value })}
        />
      </label>
      {history.length > 0 ? (
        <details className="ag-eval-history">
          <summary>
            Includes {history.length} earlier {history.length === 1 ? "message" : "messages"}
          </summary>
          <ol>
            {history.map((t, i) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: history is positional and never reordered
              <li key={i} className={t.role === "user" ? "is-user" : undefined}>
                {t.content}
              </li>
            ))}
          </ol>
        </details>
      ) : null}
      <label className="ag-field">
        <span>What a good answer does</span>
        <span className="ag-hint" id={`${ids}-criteria`}>
          One check per line, in plain words. A judge model reads the reply against each line.
        </span>
        <textarea
          rows={3}
          value={f.criteria}
          aria-describedby={`${ids}-criteria`}
          placeholder={CRITERIA_PLACEHOLDER}
          ref={criteriaRef}
          onChange={(e) => set({ criteria: e.target.value })}
        />
      </label>
      <label className="ag-field">
        <span>Reference answer (optional)</span>
        <span className="ag-hint">
          An example of a good reply. Used as a guide, not matched word for word.
        </span>
        <textarea
          rows={prefill ? 4 : 2}
          value={f.reference}
          maxLength={MAX_REFERENCE_CHARS}
          onChange={(e) => set({ reference: e.target.value })}
        />
      </label>
      {prefillTools.length > 0 ? (
        <label className="ag-eval-check">
          <input
            type="checkbox"
            checked={f.sameTools}
            onChange={(e) => set({ sameTools: e.target.checked })}
          />
          <span>
            Must call the same tools: <span className="ag-mono">{prefillTools.join(", ")}</span>
          </span>
        </label>
      ) : null}
      <details className="ag-eval-advanced" open={mode.kind === "edit" && hasAdvanced}>
        <summary>Advanced checks</summary>
        <div className="ag-eval-form__grid">
          <label className="ag-field">
            <span>Must include</span>
            <input
              value={f.expected}
              placeholder="08.00, Bandung"
              onChange={(e) => set({ expected: e.target.value })}
            />
          </label>
          <label className="ag-field">
            <span>Must not include</span>
            <input
              value={f.forbidden}
              placeholder="diskon, gratis"
              onChange={(e) => set({ forbidden: e.target.value })}
            />
          </label>
          {f.sameTools ? null : (
            <label className="ag-field">
              <span>Must call tools</span>
              <input
                value={f.tools}
                placeholder="kb_search"
                onChange={(e) => set({ tools: e.target.value })}
              />
            </label>
          )}
        </div>
        <span className="ag-hint">Separate values with commas. Text checks ignore case.</span>
      </details>
      {(tried && problem) || error ? (
        <p className="ag-error" role="alert">
          {error ?? problem}
        </p>
      ) : null}
      <div className="ag-eval-form__actions">
        <Button size="sm" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" size="sm" variant="primary" disabled={busy}>
          {busy ? "Saving…" : mode.kind === "edit" ? "Save changes" : "Save test case"}
        </Button>
      </div>
    </form>
  );
}
