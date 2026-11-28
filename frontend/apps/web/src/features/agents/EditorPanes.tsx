import type { KbDto, McpServerDto } from "@rantai/api-client";
import { Button, EmptyState, Icon, Segmented, Switch } from "@rantai/ui";
import { useState } from "react";
import { MODEL_OPTIONS } from "../workspace/data";
import {
  ANSWER_LENGTHS,
  type AgentDraft,
  PROMPT_VARIABLES,
  RISK_TIERS,
  insertVariable,
  toggleId,
} from "./agentDraft";

export type EditorTab = "general" | "knowledge" | "tools" | "access" | "advanced";

export const EDITOR_TABS: ReadonlyArray<{ id: EditorTab; label: string }> = [
  { id: "general", label: "General" },
  { id: "knowledge", label: "Knowledge" },
  { id: "tools", label: "Tools" },
  { id: "access", label: "Access" },
  { id: "advanced", label: "Advanced" },
];

const cap = (s: string) => s.charAt(0).toUpperCase() + s.slice(1);

export interface PaneProps {
  draft: AgentDraft;
  onChange: (draft: AgentDraft) => void;
}

export function GeneralPane({ draft, onChange }: PaneProps) {
  const [question, setQuestion] = useState("");
  const set = <K extends keyof AgentDraft>(key: K, value: AgentDraft[K]) =>
    onChange({ ...draft, [key]: value });
  const addQuestion = () => {
    const q = question.trim();
    if (!q || draft.openingQuestions.includes(q)) return;
    set("openingQuestions", [...draft.openingQuestions, q]);
    setQuestion("");
  };
  return (
    <div className="ag-pane">
      <label className="ag-field">
        <span>Name</span>
        <input value={draft.name} onChange={(e) => set("name", e.target.value)} />
      </label>
      <label className="ag-field">
        <span>Description</span>
        <input value={draft.description} onChange={(e) => set("description", e.target.value)} />
      </label>
      <label className="ag-field">
        <span>Intended purpose</span>
        <input
          value={draft.intendedPurpose}
          onChange={(e) => set("intendedPurpose", e.target.value)}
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
      <div className="ag-field">
        <label htmlFor="ag-instructions">Instructions</label>
        <div className="ag-prompt">
          <textarea
            id="ag-instructions"
            rows={9}
            value={draft.systemPrompt}
            onChange={(e) => set("systemPrompt", e.target.value)}
          />
          <div className="ag-prompt__bar">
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
        </div>
      </div>
      <div className="ag-field">
        <span>Opening questions</span>
        <ul className="ag-list">
          {draft.openingQuestions.map((q) => (
            <li key={q} className="ag-list__row">
              <span className="ag-list__text">{q}</span>
              <Button
                variant="ghost"
                size="sm"
                iconOnly
                aria-label={`Remove ${q}`}
                icon={<Icon name="x" size={14} />}
                onClick={() =>
                  set(
                    "openingQuestions",
                    draft.openingQuestions.filter((x) => x !== q),
                  )
                }
              />
            </li>
          ))}
        </ul>
        <div className="ag-inline">
          <input
            value={question}
            placeholder="Add a question"
            aria-label="New opening question"
            onChange={(e) => setQuestion(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter") {
                e.preventDefault();
                addQuestion();
              }
            }}
          />
          <Button size="sm" icon={<Icon name="plus" size={14} />} onClick={addQuestion}>
            Add
          </Button>
        </div>
      </div>
    </div>
  );
}

function SwitchRow({
  label,
  hint,
  checked,
  onChange,
}: {
  label: string;
  hint?: string;
  checked: boolean;
  onChange: (v: boolean) => void;
}) {
  return (
    <div className="ag-switch-row">
      <span className="ag-switch-row__text">
        <b>{label}</b>
        {hint ? <span>{hint}</span> : null}
      </span>
      <Switch checked={checked} onCheckedChange={onChange} label={label} />
    </div>
  );
}

export function KnowledgePane({ draft, onChange, kbs }: PaneProps & { kbs: readonly KbDto[] }) {
  return (
    <div className="ag-pane">
      {kbs.length === 0 ? (
        <EmptyState
          icon="doc"
          title="No knowledge bases yet"
          description="Add one under Knowledge."
        />
      ) : (
        <ul className="ag-list" aria-label="Knowledge bases">
          {kbs.map((kb) => (
            <li key={kb.id} className="ag-list__row">
              <label className="ag-check">
                <input
                  type="checkbox"
                  checked={draft.kbIds.includes(kb.id)}
                  onChange={() => onChange({ ...draft, kbIds: toggleId(draft.kbIds, kb.id) })}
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
      <div className="ag-group">
        <SwitchRow
          label="Cite sources"
          checked={draft.citeSources}
          onChange={(v) => onChange({ ...draft, citeSources: v })}
        />
        <SwitchRow
          label="Answer only from these sources"
          hint="Says so when the sources don't cover it."
          checked={draft.onlyFromSources}
          onChange={(v) => onChange({ ...draft, onlyFromSources: v })}
        />
      </div>
    </div>
  );
}

export function ToolsPane({
  draft,
  onChange,
  servers,
}: PaneProps & { servers: readonly McpServerDto[] }) {
  const tools = servers.flatMap((s) => s.tools.map((t) => ({ server: s, tool: t })));
  if (tools.length === 0) {
    return (
      <div className="ag-pane">
        <EmptyState
          icon="plug"
          title="No tools connected"
          description="Connect a server under Tools."
        />
      </div>
    );
  }
  return (
    <div className="ag-pane">
      {servers.map((server) =>
        server.tools.length === 0 ? null : (
          <div key={server.id} className="ag-field">
            <span>
              {server.name}
              {server.isEnabled ? null : <span className="ag-muted"> · disabled</span>}
            </span>
            <ul className="ag-list" aria-label={`${server.name} tools`}>
              {server.tools.map((tool) => (
                <li key={tool.id} className="ag-list__row">
                  <label className="ag-check">
                    <input
                      type="checkbox"
                      checked={draft.toolIds.includes(tool.id)}
                      onChange={() =>
                        onChange({ ...draft, toolIds: toggleId(draft.toolIds, tool.id) })
                      }
                    />
                    <span className="ag-list__text">
                      <b className="ag-mono">{tool.toolName}</b>
                      {tool.description ? <span>{tool.description}</span> : null}
                    </span>
                  </label>
                </li>
              ))}
            </ul>
          </div>
        ),
      )}
    </div>
  );
}

export function AccessPane({
  draft,
  onChange,
  onDelete,
  deleting,
}: PaneProps & { onDelete: () => void; deleting: boolean }) {
  return (
    <div className="ag-pane">
      <div className="ag-field">
        <span>Risk tier</span>
        <Segmented
          label="Risk tier"
          options={RISK_TIERS.map((t) => ({ value: t, label: cap(t) }))}
          value={draft.riskTier}
          onChange={(v) => onChange({ ...draft, riskTier: v })}
        />
      </div>
      <div className="ag-group">
        <div className="ag-switch-row">
          <span className="ag-switch-row__text">
            <b>Owner</b>
            <span>You</span>
          </span>
        </div>
        <div className="ag-switch-row">
          <span className="ag-switch-row__text">
            <b>Who can use it</b>
            <span>Everyone in your workspace once published</span>
          </span>
        </div>
      </div>
      <div className="ag-danger">
        <span className="ag-switch-row__text">
          <b>Delete agent</b>
          <span>Removes every version. Chats that used it stay.</span>
        </span>
        <Button variant="danger" size="sm" disabled={deleting} onClick={onDelete}>
          {deleting ? "Deleting…" : "Delete"}
        </Button>
      </div>
    </div>
  );
}

export function AdvancedPane({ draft, onChange }: PaneProps) {
  return (
    <div className="ag-pane">
      <div className="ag-group">
        <SwitchRow
          label="Memory"
          hint="Remembers facts across chats."
          checked={draft.memoryEnabled}
          onChange={(v) => onChange({ ...draft, memoryEnabled: v })}
        />
      </div>
      <div className="ag-field">
        <span>Answer length</span>
        <Segmented
          label="Answer length"
          options={ANSWER_LENGTHS.map((l) => ({ value: l, label: cap(l) }))}
          value={draft.answerLength}
          onChange={(v) => onChange({ ...draft, answerLength: v })}
        />
      </div>
      <label className="ag-field">
        <span>Refused topics</span>
        <textarea
          rows={4}
          placeholder="One topic per line"
          value={draft.refusedTopics}
          onChange={(e) => onChange({ ...draft, refusedTopics: e.target.value })}
        />
      </label>
    </div>
  );
}
