import type { AiPolicy, AiPolicyDto, TieAction } from "@rantai/api-client";
import { Card, Segmented, SelectMenu, SettingRow, SettingsList, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { useResource } from "../../../lib/resource";
import {
  type EngineChoice,
  decisionModelChoices,
  engineChoiceOf,
  engineHint,
  engineOf,
} from "../routing";
import type { PolicyEditor } from "./AiPolicySection";

const TIE_OPTIONS: { value: TieAction; label: string }[] = [
  { value: "higher_confidence", label: "More confident" },
  { value: "default_agent", label: "Default agent" },
];

const TIE_HINT: Record<TieAction, string> = {
  default_agent: "The default agent answers when two agents score about the same.",
  higher_confidence: "The higher-scoring agent answers, even by a small margin.",
};

/** Admin → AI policy → Agent routing: when Auto runs, which router reads the message, and how. */
export function RoutingCard({
  api,
  editor,
  dto,
}: {
  api: RantaiApi;
  editor: PolicyEditor;
  dto: AiPolicyDto;
}) {
  const { policy, saving, save } = editor;
  const routing = policy.routing;
  const available = dto.capabilities.decisionModel;
  // Only agents open to the whole workspace: anyone may land on the default, and the save checks it.
  const [defaults] = useResource(() => api.listDefaultAgentChoices(), null);
  // Decision model scores add up to 1, so two agents never score close enough to tie.
  const canTie = dto.effectiveEngine === "llm";
  const setRouting = (change: Partial<AiPolicy["routing"]>) =>
    save({ ...policy, routing: { ...routing, ...change } });
  const choice = engineChoiceOf(routing.engine);

  return (
    <Card
      headingLevel="h2"
      title="Agent routing"
      description="How Auto picks the agent for each message."
    >
      <SettingsList label="Agent routing">
        <SettingRow
          title="Auto"
          description="Offer Auto in the agent picker. Off: people always choose the agent."
          control={
            <Switch
              checked={routing.autoEnabled}
              disabled={saving}
              label="Offer Auto routing"
              onCheckedChange={(on) => setRouting({ autoEnabled: on })}
            />
          }
        />
        <SettingRow
          title="Default agent"
          description="Answers when no agent fits, and opens new chats when Auto is off."
          control={
            <SelectMenu<string>
              ariaLabel="Default agent"
              variant="inline"
              align="end"
              disabled={saving}
              value={routing.defaultAgentId ?? ""}
              options={[
                { value: "", label: "Just Chat", hint: "Built in" },
                ...(defaults.kind === "ready" ? defaults.data.data : []).map((a) => ({
                  value: a.id,
                  label: a.name,
                })),
              ]}
              onChange={(id) => setRouting({ defaultAgentId: id || null })}
            />
          }
        />
        {canTie ? (
          <SettingRow
            title="When two agents fit equally"
            description={TIE_HINT[routing.onTie]}
            control={
              <Segmented<TieAction>
                label="When two agents fit equally"
                value={routing.onTie}
                options={TIE_OPTIONS}
                onChange={(onTie) => setRouting({ onTie })}
              />
            }
          />
        ) : null}
        <SettingRow
          title="Router"
          description={engineHint(choice, dto.effectiveEngine, available)}
          control={
            <Segmented<EngineChoice>
              label="Router"
              value={choice}
              options={[
                { value: "automatic", label: "Automatic" },
                { value: "llm", label: "Language model" },
                { value: "decision_model", label: "Decision model", disabled: !available },
              ]}
              onChange={(next) => {
                if (!saving) setRouting({ engine: engineOf(next) });
              }}
            />
          }
        />
        {available && dto.effectiveEngine === "decision_model" ? (
          <DecisionModelRow
            api={api}
            value={routing.decisionModel ?? null}
            disabled={saving}
            onChange={(decisionModel) => setRouting({ decisionModel })}
          />
        ) : null}
      </SettingsList>
      <details className="aip-advanced">
        <summary>Fine-tuning</summary>
        <div className="aip-numbers">
          <NumberField
            label="Switch threshold"
            hint="How sure Auto must be before moving a chat to another agent."
            value={routing.switchThreshold}
            disabled={saving}
            onCommit={(switchThreshold) => setRouting({ switchThreshold })}
          />
          {canTie ? (
            <NumberField
              label="Tie margin"
              hint="Score gap at or below which two agents count as equally good."
              value={routing.tieMargin}
              disabled={saving}
              onCommit={(tieMargin) => setRouting({ tieMargin })}
            />
          ) : null}
        </div>
        {available ? (
          <SettingsList label="Router comparison">
            <SettingRow
              title="Compare routers"
              description="Also ask the other router and log where they disagree. Never changes the answer; doubles routing cost."
              control={
                <Switch
                  checked={routing.compare ?? false}
                  disabled={saving}
                  label="Compare routers in the background"
                  onCheckedChange={(compare) => setRouting({ compare })}
                />
              }
            />
          </SettingsList>
        ) : null}
      </details>
    </Card>
  );
}

/** The decision model a tenant routes with; the catalog loads only when this row is shown. */
function DecisionModelRow({
  api,
  value,
  disabled,
  onChange,
}: {
  api: RantaiApi;
  value: string | null;
  disabled: boolean;
  onChange: (model: string | null) => void;
}) {
  const [catalog, reload] = useResource(() => api.getAdminDecisionModels(), null);
  const ready = catalog.kind === "ready" ? catalog.data : null;
  const options = ready ? decisionModelChoices(ready.models, ready.defaultModel, value) : [];
  const description =
    catalog.kind === "error" ? (
      <>
        The model list didn't load.{" "}
        <button type="button" className="aip-link" onClick={reload}>
          Try again
        </button>
      </>
    ) : (
      "Billed on input tokens only. Prices are per million tokens."
    );

  return (
    <SettingRow
      title="Decision model"
      description={description}
      control={
        <SelectMenu<string>
          ariaLabel="Decision model"
          variant="inline"
          align="end"
          disabled={disabled || !ready}
          value={value ?? ""}
          options={options}
          {...(ready ? {} : { display: catalog.kind === "loading" ? "Loading…" : "Unavailable" })}
          onChange={(id) => onChange(id || null)}
        />
      }
    />
  );
}

/** A 0–1 value that saves on blur or Enter, and only when it changed and is in range. */
function NumberField({
  label,
  hint,
  value,
  disabled,
  onCommit,
}: {
  label: string;
  hint: string;
  value: number;
  disabled: boolean;
  onCommit: (value: number) => void;
}) {
  const [draft, setDraft] = useState(String(value));
  useEffect(() => setDraft(String(value)), [value]);
  const parsed = Number(draft);
  const valid = draft.trim() !== "" && Number.isFinite(parsed) && parsed >= 0 && parsed <= 1;
  const commit = () => {
    if (valid && parsed !== value) onCommit(parsed);
    else if (!valid) setDraft(String(value));
  };
  return (
    <label className="field">
      <span className="field__label">{label}</span>
      <input
        className="field__input rai-mono"
        type="number"
        inputMode="decimal"
        min={0}
        max={1}
        step={0.05}
        disabled={disabled}
        aria-invalid={!valid}
        value={draft}
        onChange={(e) => setDraft(e.target.value)}
        onBlur={commit}
        onKeyDown={(e) => {
          if (e.key === "Enter") commit();
        }}
      />
      <span className="field__hint">{hint}</span>
    </label>
  );
}
