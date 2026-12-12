import type { KbDto, McpServerDto } from "@rantai/api-client";
import { Badge, EmptyState, Segmented, SelectMenu, Switch } from "@rantai/ui";
import type { ReactNode } from "react";
import { MODEL_MENU_OPTIONS } from "../workspace/data";
import { PhraseListField } from "./PhraseListField";
import { ToolPicker, pickableTools } from "./ToolPicker";
import {
  ANSWER_LENGTHS,
  type AgentDraft,
  MAX_ROUTE_EXAMPLES,
  RISK_TIERS,
  toggleId,
} from "./agentDraft";
import { capitalize } from "./buildRequest";

export interface PaneProps {
  draft: AgentDraft;
  onChange: (draft: AgentDraft) => void;
}

export function BasicsPane({
  draft,
  onChange,
  isDefault = false,
  photo,
}: PaneProps & { isDefault?: boolean; photo?: ReactNode }) {
  const set = <K extends keyof AgentDraft>(key: K, value: AgentDraft[K]) =>
    onChange({ ...draft, [key]: value });
  return (
    <div className="ag-pane">
      {photo}
      <label className="ag-field">
        <span>Name</span>
        <input value={draft.name} onChange={(e) => set("name", e.target.value)} />
      </label>
      <label className="ag-field">
        <span>Description</span>
        <input value={draft.description} onChange={(e) => set("description", e.target.value)} />
      </label>
      {isDefault ? null : (
        <label className="ag-field">
          <span>Intended purpose</span>
          <input
            value={draft.intendedPurpose}
            onChange={(e) => set("intendedPurpose", e.target.value)}
          />
        </label>
      )}
    </div>
  );
}

export function RoutingPane({
  draft,
  onChange,
  workspaceExamples,
}: PaneProps & {
  /** Examples admins added for this agent, shown under its own. */
  workspaceExamples?: ReactNode;
}) {
  return (
    <div className="ag-pane">
      <div className="ag-group">
        <SwitchRow
          label="Auto can pick this agent"
          hint="Off: it answers only when someone chooses it. Saving applies this right away."
          checked={draft.routable}
          onChange={(routable) => onChange({ ...draft, routable })}
        />
      </div>
      {draft.routable ? (
        <PhraseListField
          label="Example prompts"
          hint="Messages this agent should answer. Auto matches new messages against them, so include both Bahasa Indonesia and English."
          placeholder="Berapa sisa cuti saya tahun ini?"
          addLabel="New example prompt"
          phrases={draft.routeExamples}
          onChange={(routeExamples) => onChange({ ...draft, routeExamples })}
          max={MAX_ROUTE_EXAMPLES}
        />
      ) : null}
      {draft.routable ? workspaceExamples : null}
    </div>
  );
}

export function SwitchRow({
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
  embedded = false,
}: PaneProps & { servers: readonly McpServerDto[]; embedded?: boolean }) {
  if (servers.every((s) => pickableTools(s, draft.toolIds).length === 0)) {
    return embedded ? null : (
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
    <div className={embedded ? "tl-section" : "ag-pane"}>
      <ToolPicker
        servers={servers}
        toolIds={draft.toolIds}
        onChange={(toolIds) => onChange({ ...draft, toolIds })}
      />
    </div>
  );
}

export function AnswersPane({ draft, onChange }: PaneProps) {
  return (
    <div className="ag-pane">
      <div className="ag-field">
        <span>Model</span>
        <SelectMenu
          ariaLabel="Model"
          value={draft.modelId}
          options={MODEL_MENU_OPTIONS}
          onChange={(modelId) => onChange({ ...draft, modelId })}
        />
      </div>
      <div className="ag-field">
        <span>Answer length</span>
        <Segmented
          label="Answer length"
          options={ANSWER_LENGTHS.map((l) => ({ value: l, label: capitalize(l) }))}
          value={draft.answerLength}
          onChange={(v) => onChange({ ...draft, answerLength: v })}
        />
      </div>
      <div className="ag-group">
        <SwitchRow
          label="Memory"
          hint="Remembers facts across chats."
          checked={draft.memoryEnabled}
          onChange={(v) => onChange({ ...draft, memoryEnabled: v })}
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
      <div className="ag-field">
        <span>Risk tier</span>
        <Segmented
          label="Risk tier"
          options={RISK_TIERS.map((t) => ({ value: t, label: capitalize(t) }))}
          value={draft.riskTier}
          onChange={(riskTier) => onChange({ ...draft, riskTier })}
        />
      </div>
    </div>
  );
}
