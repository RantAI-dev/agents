import type { RantaiApi } from "@rantai/api-client";
import { Badge, Button, Eyebrow, Icon, PixelAgentTile } from "@rantai/ui";
import { type FormEvent, useState } from "react";
import { MODEL_OPTIONS } from "../workspace/data";
import { ChangeList } from "./EditorSidePanel";
import { type AgentDraft, BUILDER_STEPS, applyBuilderAnswer } from "./agentDraft";
import { agentGlyph, diffDrafts, draftWithAi } from "./aiDraft";
import type { DraftChange } from "./buildRequest";

interface BuilderLine {
  id: number;
  from: "builder" | "user";
  text: string;
  changes?: DraftChange[];
}

export interface CreateAgentViewProps {
  api: RantaiApi;
  initialDraft: AgentDraft;
  onBack: () => void;
  /** Persists the draft (published when `publish`); nothing is saved before this. */
  onCreate: (draft: AgentDraft, publish: boolean) => Promise<void>;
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
  api,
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
  const [thinking, setThinking] = useState(false);
  const [saving, setSaving] = useState<"draft" | "publish" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const current = BUILDER_STEPS[step];

  const say = (said: string, reply: string, changes: DraftChange[] = []) =>
    setLines((l) => [
      ...l,
      { id: l.length, from: "user", text: said },
      { id: l.length + 1, from: "builder", text: reply, changes },
    ]);

  const nextPrompt = (at: number) =>
    BUILDER_STEPS[at]?.question ??
    "Your draft is ready. Save or publish it, or tell me what to change.";

  /** One-tap chips stay instant and local; they map onto a known field. */
  const pick = (chip: string) => {
    if (!current) return;
    setDraft((d) => applyBuilderAnswer(d, current.id, chip));
    say(chip, nextPrompt(step + 1));
    setStep((s) => s + 1);
  };

  /** Typed text goes to the drafting model; offline, the step's own rule answers instead. */
  const ask = (text: string) => {
    const t = text.trim();
    if (!t || thinking) return;
    setInput("");
    setThinking(true);
    const asked = current;
    const prompt = asked ? `${asked.question}\nAnswer: ${t}` : t;
    void draftWithAi(api, draft, prompt).then((result) => {
      const local =
        result.source === "offline" && asked ? applyBuilderAnswer(draft, asked.id, t) : null;
      const next = local ?? result.draft;
      setDraft(next);
      const changes = local ? diffDrafts(draft, local) : result.changes;
      if (asked) {
        say(t, nextPrompt(step + 1), changes);
        setStep((s) => s + 1);
      } else {
        say(
          t,
          changes.length === 0
            ? "Nothing to change there."
            : result.summary || "Updated the draft.",
          changes,
        );
      }
      setThinking(false);
    });
  };

  const submit = (e: FormEvent) => {
    e.preventDefault();
    ask(input);
  };

  const save = (publish: boolean) => {
    setSaving(publish ? "publish" : "draft");
    setError(null);
    onCreate(draft, publish).catch(() => {
      setError(publish ? "Couldn't publish the agent. Try again." : "Couldn't save the draft.");
      setSaving(null);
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
        <Button size="sm" disabled={saving !== null} onClick={() => save(false)}>
          {saving === "draft" ? "Saving…" : "Save draft"}
        </Button>
        <Button variant="primary" size="sm" disabled={saving !== null} onClick={() => save(true)}>
          {saving === "publish" ? "Publishing…" : "Publish agent"}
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
                    <span className="ag-msg__body">
                      <span>{line.text}</span>
                      {line.changes && line.changes.length > 0 ? (
                        <ChangeList changes={line.changes} />
                      ) : null}
                    </span>
                  </li>
                ))}
                {thinking ? (
                  <li className="ag-msg ag-msg--thinking">
                    <span className="ag-msg__tag">
                      <Icon name="sparkle" size={13} />
                    </span>
                    <span>Drafting…</span>
                  </li>
                ) : null}
              </ol>
              {current ? (
                <div className="ag-chips" aria-label="Quick answers">
                  {current.chips.map((c) => (
                    <button
                      key={c}
                      type="button"
                      className="ag-chip"
                      disabled={thinking}
                      onClick={() => pick(c)}
                    >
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
                  disabled={!input.trim() || thinking}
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
          <PixelAgentTile glyph={agentGlyph(draft)} />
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
          <Eyebrow>Instructions</Eyebrow>
          <pre className="ag-inset">
            {draft.systemPrompt || "Instructions appear as you answer."}
          </pre>
        </div>
        {draft.openingQuestions.length > 0 ? (
          <div className="ag-preview__section">
            <Eyebrow count={draft.openingQuestions.length}>Opening questions</Eyebrow>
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
