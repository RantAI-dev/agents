import { Badge, Icon, Segmented, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import { policyInfo } from "../tools/tools";
import { MODEL_MENU_OPTIONS } from "../workspace/data";
import { SwitchRow } from "./EditorPanes";
import { OpeningQuestionsField } from "./OpeningQuestionsField";
import {
  ANSWER_LENGTHS,
  type AgentDraft,
  PROMPT_VARIABLES,
  RISK_TIERS,
  insertVariable,
  toggleId,
} from "./agentDraft";
import type { EditorSources } from "./agentsApi";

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
  sources?: EditorSources;
  onChange: (draft: AgentDraft) => void;
}

/** The "Configure manually" workspace: identity, prompt, knowledge, tools, and advanced options. */
export function CreateManualForm({
  draft,
  modelLabel,
  sources = { kbs: [], servers: [] },
  onChange,
}: CreateManualFormProps) {
  const [kbOpen, setKbOpen] = useState(sources.kbs.length > 0 || draft.kbIds.length > 0);
  const [toolsOpen, setToolsOpen] = useState(
    sources.servers.some((s) => s.tools.length > 0) || draft.toolIds.length > 0,
  );
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const set = <K extends keyof AgentDraft>(key: K, value: AgentDraft[K]) =>
    onChange({ ...draft, [key]: value });
  const totalTools = sources.servers.reduce((n, s) => n + s.tools.length, 0);

  const toggleKb = (kbId: string) => {
    const nextIds = toggleId(draft.kbIds, kbId);
    onChange({
      ...draft,
      kbIds: nextIds,
      citeSources: nextIds.length > 0 && draft.kbIds.length === 0 ? true : draft.citeSources,
    });
  };

  return (
    <div className="acr-form" aria-label="Agent details">
      <div className="acr-form__intro">
        <h2>Agent details</h2>
        <p>
          Configure identity, instructions, knowledge bases, and tools. Workspace sharing opens in
          the editor once saved.
        </p>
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
          aria-expanded={kbOpen}
          aria-controls="acr-kb-body"
          onClick={() => setKbOpen((v) => !v)}
        >
          <span className="acr-advanced__title">
            <Icon name="doc" size={15} />
            Knowledge bases
            {draft.kbIds.length > 0 ? (
              <Badge tone="accent">{draft.kbIds.length} attached</Badge>
            ) : null}
          </span>
          <Icon name={kbOpen ? "chevron-down" : "chevron-right"} size={15} />
        </button>
        {kbOpen ? (
          <div className="acr-advanced__body" id="acr-kb-body">
            {sources.kbs.length === 0 ? (
              <p className="ag-muted">No knowledge bases yet. Add one under Knowledge.</p>
            ) : (
              <ul className="ag-list" aria-label="Knowledge bases">
                {sources.kbs.map((kb) => (
                  <li key={kb.id} className="ag-list__row">
                    <label className="ag-check">
                      <input
                        type="checkbox"
                        checked={draft.kbIds.includes(kb.id)}
                        onChange={() => toggleKb(kb.id)}
                      />
                      <span className="ag-list__text">
                        <b>{kb.name}</b>
                        <span>
                          {kb.documentCount} {kb.documentCount === 1 ? "doc" : "docs"}
                        </span>
                      </span>
                    </label>
                  </li>
                ))}
              </ul>
            )}
          </div>
        ) : null}
      </div>

      <div className="acr-advanced">
        <button
          type="button"
          className="acr-advanced__toggle"
          aria-expanded={toolsOpen}
          aria-controls="acr-tools-body"
          onClick={() => setToolsOpen((v) => !v)}
        >
          <span className="acr-advanced__title">
            <Icon name="plug" size={15} />
            Tools
            {draft.toolIds.length > 0 ? (
              <Badge tone="accent">{draft.toolIds.length} attached</Badge>
            ) : null}
          </span>
          <Icon name={toolsOpen ? "chevron-down" : "chevron-right"} size={15} />
        </button>
        {toolsOpen ? (
          <div className="acr-advanced__body" id="acr-tools-body">
            {totalTools === 0 ? (
              <p className="ag-muted">No tools connected yet. Connect a server under Tools.</p>
            ) : (
              sources.servers.map((server) =>
                server.tools.length === 0 ? null : (
                  <div key={server.id} className="ag-field">
                    <span>
                      {server.name}
                      {server.isEnabled ? null : <span className="ag-muted"> · disabled</span>}
                    </span>
                    <ul className="ag-list" aria-label={`${server.name} tools`}>
                      {server.tools.map((tool) => {
                        const policy = policyInfo(tool.approvalPolicy);
                        return (
                          <li key={tool.id} className="ag-list__row">
                            <label className="ag-check">
                              <input
                                type="checkbox"
                                checked={draft.toolIds.includes(tool.id)}
                                onChange={() => set("toolIds", toggleId(draft.toolIds, tool.id))}
                              />
                              <span className="ag-list__text">
                                <b className="ag-mono">{tool.toolName}</b>
                                {tool.description ? <span>{tool.description}</span> : null}
                              </span>
                            </label>
                            <Badge tone={policy.tone} data-policy={tool.approvalPolicy}>
                              {policy.label}
                            </Badge>
                          </li>
                        );
                      })}
                    </ul>
                  </div>
                ),
              )
            )}
          </div>
        ) : null}
      </div>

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
