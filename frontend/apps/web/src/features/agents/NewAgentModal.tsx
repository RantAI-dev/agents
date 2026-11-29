import { Button, Icon, Modal, Segmented, Switch } from "@rantai/ui";
import { type FormEvent, useEffect, useState } from "react";
import { MODEL_OPTIONS } from "../workspace/data";
import { ANSWER_LENGTHS, type AgentDraft, RISK_TIERS } from "./agentDraft";

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

export interface NewAgentModalProps {
  open: boolean;
  initialDraft: AgentDraft;
  onClose: () => void;
  onCreate: (draft: AgentDraft, publish: boolean) => Promise<void>;
  /** Switches to the conversational AI builder (`CreateAgentView`) with the current draft. */
  onUseAi: (draft: AgentDraft) => void;
}

/** Centered creation modal for a new agent, with an inline AI-builder switch. */
export function NewAgentModal({
  open,
  initialDraft,
  onClose,
  onCreate,
  onUseAi,
}: NewAgentModalProps) {
  const [draft, setDraft] = useState<AgentDraft>(initialDraft);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [saving, setSaving] = useState<"draft" | "publish" | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (open) {
      setDraft(initialDraft);
      setAdvancedOpen(false);
      setSaving(null);
      setError(null);
    }
  }, [open, initialDraft]);

  const set = <K extends keyof AgentDraft>(key: K, value: AgentDraft[K]) =>
    setDraft((d) => ({ ...d, [key]: value }));

  const save = (publish: boolean) => {
    if (!draft.name.trim() || saving !== null) return;
    setSaving(publish ? "publish" : "draft");
    setError(null);
    onCreate(draft, publish)
      .then(() => onClose())
      .catch(() => {
        setError(publish ? "Couldn't create the agent. Try again." : "Couldn't save the draft.");
        setSaving(null);
      });
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    save(true);
  };

  return (
    <Modal open={open} onClose={onClose} title="New agent">
      <form className="cmodal" onSubmit={submit} aria-label="New agent">
        <button type="button" className="cmodal__sublink" onClick={() => onUseAi(draft)}>
          Set up with AI instead
        </button>

        <label className="cmodal__field">
          <span>Name</span>
          <input
            className="cmodal__input"
            value={draft.name}
            placeholder="Daily briefing"
            onChange={(e) => set("name", e.target.value)}
            required
          />
        </label>

        <label className="cmodal__field">
          <span>Description</span>
          <input
            className="cmodal__input"
            value={draft.description}
            placeholder="Short summary of what this agent does"
            onChange={(e) => set("description", e.target.value)}
          />
        </label>

        <div className="cmodal__field">
          <label htmlFor="new-agent-instructions">Instructions</label>
          <div className="cmodal__box">
            <textarea
              id="new-agent-instructions"
              className="cmodal__textarea"
              rows={5}
              placeholder="Give instructions for how you want this agent to behave"
              value={draft.systemPrompt}
              onChange={(e) => set("systemPrompt", e.target.value)}
            />
            <div className="cmodal__box-foot">
              <select
                aria-label="Answer length"
                className="cmodal__inline-select"
                value={draft.answerLength}
                onChange={(e) =>
                  set(
                    "answerLength",
                    e.target.value === "short" || e.target.value === "thorough"
                      ? e.target.value
                      : "balanced",
                  )
                }
              >
                {ANSWER_LENGTHS.map((len) => (
                  <option key={len} value={len}>
                    {cap(len)} answers
                  </option>
                ))}
              </select>
              <select
                aria-label="Default model"
                className="cmodal__inline-select"
                value={draft.modelId}
                onChange={(e) => set("modelId", e.target.value)}
              >
                {MODEL_OPTIONS.map((m) => (
                  <option key={m.id} value={m.id}>
                    {m.label}
                  </option>
                ))}
              </select>
            </div>
          </div>
        </div>

        <div className="cmodal__callout">
          You can connect knowledge bases, MCP tools, pipelines, and workspace sharing in the agent
          editor right after creating it.
        </div>

        <button
          type="button"
          className="cmodal__disclosure"
          aria-expanded={advancedOpen}
          onClick={() => setAdvancedOpen((v) => !v)}
        >
          <span>Advanced settings</span>
          <Icon name={advancedOpen ? "chevron-down" : "chevron-right"} size={15} />
        </button>

        {advancedOpen ? (
          <div className="cmodal__disclosure-body">
            <div className="cmodal__field">
              <span>Risk tier</span>
              <Segmented
                label="Risk tier"
                options={RISK_TIERS.map((t) => ({ value: t, label: cap(t) }))}
                value={draft.riskTier}
                onChange={(v) => set("riskTier", v)}
              />
            </div>
            <div className="ag-switch-row">
              <span className="ag-switch-row__text">
                <b>Cite sources</b>
                <span>Include inline citations when grounded on knowledge bases.</span>
              </span>
              <Switch
                checked={draft.citeSources}
                onCheckedChange={(v) => set("citeSources", v)}
                label="Cite sources"
              />
            </div>
            <div className="ag-switch-row">
              <span className="ag-switch-row__text">
                <b>Memory</b>
                <span>Remember useful facts across conversations.</span>
              </span>
              <Switch
                checked={draft.memoryEnabled}
                onCheckedChange={(v) => set("memoryEnabled", v)}
                label="Memory"
              />
            </div>
            <label className="cmodal__field">
              <span>Refused topics</span>
              <input
                className="cmodal__input"
                placeholder="Topics this agent should decline"
                value={draft.refusedTopics}
                onChange={(e) => set("refusedTopics", e.target.value)}
              />
            </label>
          </div>
        ) : null}

        {error ? (
          <p className="cmodal__error" role="alert">
            {error}
          </p>
        ) : null}

        <div className="cmodal__actions">
          <Button variant="ghost" size="sm" onClick={onClose}>
            Cancel
          </Button>
          <Button
            size="sm"
            disabled={saving !== null || !draft.name.trim()}
            onClick={() => save(false)}
          >
            {saving === "draft" ? "Saving…" : "Save draft"}
          </Button>
          <Button
            type="submit"
            variant="primary"
            size="sm"
            disabled={saving !== null || !draft.name.trim()}
          >
            {saving === "publish" ? "Creating…" : "Create"}
          </Button>
        </div>
      </form>
    </Modal>
  );
}
