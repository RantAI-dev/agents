import { Icon, Segmented, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import { MODEL_MENU_OPTIONS } from "../workspace/data";
import { SwitchRow } from "./EditorPanes";
import { OpeningQuestionsField } from "./OpeningQuestionsField";
import {
  ANSWER_LENGTHS,
  type AgentDraft,
  PROMPT_VARIABLES,
  RISK_TIERS,
  insertVariable,
} from "./agentDraft";

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

const ANSWER_LENGTH_OPTIONS = ANSWER_LENGTHS.map((len) => ({
  value: len,
  label: `${cap(len)} answers`,
}));

function Keyed({ k, v }: { k: string; v: string }) {
  return (
    <>
      <span className="acr-box__key">{k}</span>
      {v}
    </>
  );
}

export interface CreateManualFormProps {
  draft: AgentDraft;
  modelLabel: string;
  onChange: (draft: AgentDraft) => void;
}

/** The "Configure manually" workspace: every field the builder chat would otherwise fill. */
export function CreateManualForm({ draft, modelLabel, onChange }: CreateManualFormProps) {
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const set = <K extends keyof AgentDraft>(key: K, value: AgentDraft[K]) =>
    onChange({ ...draft, [key]: value });

  return (
    <div className="acr-form" aria-label="Agent details">
      <div className="acr-form__intro">
        <h2>Agent details</h2>
        <p>Knowledge, tools and sharing open in the editor once the agent is saved.</p>
      </div>

      <div className="acr-form__pair">
        <label className="ag-field">
          <span>Name</span>
          <input
            value={draft.name}
            placeholder="Daily briefing"
            onChange={(e) => set("name", e.target.value)}
          />
        </label>
        <label className="ag-field">
          <span>Description</span>
          <input
            value={draft.description}
            placeholder="What this agent does, in one line"
            onChange={(e) => set("description", e.target.value)}
          />
        </label>
      </div>

      <div className="ag-field">
        <label htmlFor="acr-instructions">Instructions</label>
        <div className="acr-box">
          <textarea
            id="acr-instructions"
            className="acr-box__input"
            rows={9}
            placeholder="How should this agent behave? What should it always or never do?"
            value={draft.systemPrompt}
            onChange={(e) => set("systemPrompt", e.target.value)}
          />
          <div className="acr-box__vars">
            <span className="ag-label">Insert</span>
            {PROMPT_VARIABLES.map((v) => (
              <button
                key={v}
                type="button"
                className="ag-var"
                onClick={() => set("systemPrompt", insertVariable(draft.systemPrompt, v))}
              >
                {v}
              </button>
            ))}
          </div>
          <div className="acr-box__foot">
            <SelectMenu
              variant="inline"
              ariaLabel="Answer length"
              value={draft.answerLength}
              options={ANSWER_LENGTH_OPTIONS}
              display={<Keyed k="Answers" v={cap(draft.answerLength)} />}
              onChange={(v) => set("answerLength", v)}
            />
            <SelectMenu
              variant="inline"
              align="end"
              ariaLabel="Model"
              value={draft.modelId}
              options={MODEL_MENU_OPTIONS}
              display={<Keyed k="Model" v={modelLabel} />}
              onChange={(v) => set("modelId", v)}
            />
          </div>
        </div>
      </div>

      <OpeningQuestionsField
        questions={draft.openingQuestions}
        onChange={(qs) => set("openingQuestions", qs)}
      />

      <div className="acr-advanced">
        <button
          type="button"
          className="acr-advanced__toggle"
          aria-expanded={advancedOpen}
          aria-controls="acr-advanced-body"
          onClick={() => setAdvancedOpen((v) => !v)}
        >
          <span className="acr-advanced__title">
            <Icon name="sliders" size={15} />
            Advanced settings
          </span>
          <Icon name={advancedOpen ? "chevron-down" : "chevron-right"} size={15} />
        </button>
        {advancedOpen ? (
          <div className="acr-advanced__body" id="acr-advanced-body">
            <div className="ag-field">
              <span>Risk tier</span>
              <Segmented
                label="Risk tier"
                options={RISK_TIERS.map((t) => ({ value: t, label: cap(t) }))}
                value={draft.riskTier}
                onChange={(v) => set("riskTier", v)}
              />
            </div>
            <div className="ag-group">
              <SwitchRow
                label="Cite sources"
                hint="Inline citations when grounded on knowledge bases."
                checked={draft.citeSources}
                onChange={(v) => set("citeSources", v)}
              />
              <SwitchRow
                label="Answer only from sources"
                hint="Declines when the attached sources don't cover it."
                checked={draft.onlyFromSources}
                onChange={(v) => set("onlyFromSources", v)}
              />
              <SwitchRow
                label="Memory"
                hint="Remembers useful facts across conversations."
                checked={draft.memoryEnabled}
                onChange={(v) => set("memoryEnabled", v)}
              />
            </div>
            <label className="ag-field">
              <span>Refused topics</span>
              <textarea
                rows={3}
                placeholder="One topic per line"
                value={draft.refusedTopics}
                onChange={(e) => set("refusedTopics", e.target.value)}
              />
            </label>
          </div>
        ) : null}
      </div>
    </div>
  );
}
