import { Badge, Button, Icon } from "@rantai/ui";
import { type FormEvent, useState } from "react";
import { MODEL_OPTIONS } from "../workspace/data";
import { type AgentDraft, BUILDER_STEPS, applyBuilderAnswer } from "./agentDraft";
import { applyBuildRequest } from "./buildRequest";

interface BuilderLine {
  id: number;
  from: "builder" | "user";
  text: string;
}

export interface CreateAgentViewProps {
  initialDraft: AgentDraft;
  onBack: () => void;
  /** Persists the draft; nothing is saved before this. */
  onCreate: (draft: AgentDraft) => Promise<void>;
  initialManual?: boolean;
}

function opening(draft: AgentDraft): BuilderLine[] {
  const first = BUILDER_STEPS[0];
  const greet = draft.name
    ? `Starting from ${draft.name}. Change anything, or answer a few questions.`
    : "Let's build an agent. Answer a few quick questions; the draft updates as you go.";
  return [
    { id: 0, from: "builder", text: greet },
    ...(first ? [{ id: 1, from: "builder" as const, text: first.question }] : []),
  ];
}

export function modelLabel(id: string): string {
  return MODEL_OPTIONS.find((m) => m.id === id)?.label ?? id;
}

export function CreateAgentView({
  initialDraft,
  onBack,
  onCreate,
  initialManual = false,
}: CreateAgentViewProps) {
  const [draft, setDraft] = useState<AgentDraft>(initialDraft);
  const [lines, setLines] = useState<BuilderLine[]>(() => opening(initialDraft));
  const [step, setStep] = useState(0);
  const [input, setInput] = useState("");
  const [manual, setManual] = useState(initialManual);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const current = BUILDER_STEPS[step];

  const answer = (text: string) => {
    const t = text.trim();
    if (!t) return;
    const base = lines.length;
    const said: BuilderLine = { id: base, from: "user", text: t };
    if (current) {
      setDraft((d) => applyBuilderAnswer(d, current.id, t));
      const next = BUILDER_STEPS[step + 1];
      const reply = next
        ? next.question
        : "Your draft is ready. Create it, or tell me what to change.";
      setLines((l) => [...l, said, { id: base + 1, from: "builder", text: reply }]);
      setStep((s) => s + 1);
    } else {
      const { draft: changed, changes } = applyBuildRequest(draft, t);
      setDraft(changed);
      const reply =
        changes.length > 0
          ? `Updated ${changes.map((c) => c.label.toLowerCase()).join(", ")}.`
          : "Nothing to change there.";
      setLines((l) => [...l, said, { id: base + 1, from: "builder", text: reply }]);
    }
    setInput("");
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    answer(input);
  };

  const create = () => {
    setSaving(true);
    setError(null);
    onCreate(draft).catch(() => {
      setError("Couldn't create the agent. Try again.");
      setSaving(false);
    });
  };

  const set = <K extends keyof AgentDraft>(key: K, value: AgentDraft[K]) =>
    setDraft((d) => ({ ...d, [key]: value }));

  return (
    <section className="ag-create" aria-label="Create agent">
      <header className="ag-topbar">
        <Button
          variant="ghost"
          size="sm"
          icon={<Icon name="chevron-left" size={15} />}
          onClick={onBack}
        >
          Agents
        </Button>
        <span className="ag-topbar__title">New agent</span>
        <span className="ag-spacer" />
        <Button variant="ghost" size="sm" onClick={() => setManual((m) => !m)}>
          {manual ? "Back to chat" : "Fill in manually"}
        </Button>
        <Button variant="primary" size="sm" disabled={saving} onClick={create}>
          {saving ? "Creating…" : "Create agent"}
        </Button>
      </header>

      <div className="ag-split">
        <div className="ag-builder">
          {manual ? (
            <div className="ag-form" aria-label="Agent details">
              <label className="ag-field">
                <span>Name</span>
                <input value={draft.name} onChange={(e) => set("name", e.target.value)} />
              </label>
              <label className="ag-field">
                <span>Description</span>
                <input
                  value={draft.description}
                  onChange={(e) => set("description", e.target.value)}
                />
              </label>
              <label className="ag-field">
                <span>Model</span>
                <select value={draft.modelId} onChange={(e) => set("modelId", e.target.value)}>
                  {MODEL_OPTIONS.map((m) => (
                    <option key={m.id} value={m.id}>
                      {m.label}
                    </option>
                  ))}
                </select>
              </label>
              <label className="ag-field">
                <span>Instructions</span>
                <textarea
                  rows={8}
                  value={draft.systemPrompt}
                  onChange={(e) => set("systemPrompt", e.target.value)}
                />
              </label>
            </div>
          ) : (
            <>
              <ol className="ag-chat" aria-label="Builder conversation" aria-live="polite">
                {lines.map((line) => (
                  <li
                    key={line.id}
                    className={line.from === "user" ? "ag-msg ag-msg--user" : "ag-msg"}
                  >
                    {line.from === "builder" ? (
                      <span className="ag-msg__tag">
                        <Icon name="sparkle" size={13} />
                      </span>
                    ) : null}
                    <span>{line.text}</span>
                  </li>
                ))}
              </ol>
              {current ? (
                <div className="ag-chips" aria-label="Quick answers">
                  {current.chips.map((c) => (
                    <button key={c} type="button" className="ag-chip" onClick={() => answer(c)}>
                      {c}
                    </button>
                  ))}
                </div>
              ) : null}
              <form className="ag-ask" onSubmit={submit}>
                <input
                  value={input}
                  onChange={(e) => setInput(e.target.value)}
                  placeholder={current ? "Or type your own answer" : "Describe a change"}
                  aria-label="Message the builder"
                />
                <Button
                  type="submit"
                  variant="primary"
                  size="sm"
                  iconOnly
                  aria-label="Send"
                  disabled={!input.trim()}
                  icon={<Icon name="arrow-up" size={15} />}
                />
              </form>
            </>
          )}
        </div>

        <DraftPreview draft={draft} error={error} />
      </div>
    </section>
  );
}

function DraftPreview({ draft, error }: { draft: AgentDraft; error: string | null }) {
  return (
    <aside className="ag-preview" aria-label="Draft preview">
      <div className="ag-preview__card">
        <div className="ag-preview__head">
          <span className="ag-avatar" aria-hidden="true">
            <Icon name="bot" size={18} />
          </span>
          <div className="ag-preview__titles">
            <b>{draft.name || "Untitled agent"}</b>
            <span>{draft.description || "No description yet"}</span>
          </div>
          <Badge tone="neutral">Draft</Badge>
        </div>
        <dl className="ag-preview__grid">
          <div>
            <dt>Model</dt>
            <dd>{modelLabel(draft.modelId)}</dd>
          </div>
          <div>
            <dt>Risk tier</dt>
            <dd className="ag-cap">{draft.riskTier}</dd>
          </div>
          <div>
            <dt>Answers</dt>
            <dd className="ag-cap">{draft.answerLength}</dd>
          </div>
          <div>
            <dt>Sources</dt>
            <dd>
              {draft.onlyFromSources ? "Only from sources" : draft.citeSources ? "Cited" : "Off"}
            </dd>
          </div>
        </dl>
        <div className="ag-preview__section">
          <span className="ag-label">Instructions</span>
          <pre className="ag-inset">
            {draft.systemPrompt || "Instructions appear as you answer."}
          </pre>
        </div>
        {draft.openingQuestions.length > 0 ? (
          <div className="ag-preview__section">
            <span className="ag-label">Opening questions</span>
            <ul className="ag-questions">
              {draft.openingQuestions.map((q) => (
                <li key={q}>{q}</li>
              ))}
            </ul>
          </div>
        ) : null}
        {error ? (
          <p className="ag-error" role="alert">
            {error}
          </p>
        ) : null}
      </div>
    </aside>
  );
}
