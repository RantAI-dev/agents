import type {
  AgentDto,
  AiPolicy,
  AiPolicyDto,
  RetractedRetention,
  TieAction,
} from "@rantai/api-client";
import { Button, Card, Segmented, SelectMenu, SettingRow, SettingsList, Switch } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, useResource } from "../../../lib/resource";
import { DEFAULT_JUST_CHAT_PURPOSE } from "../../agents/agentDraft";
import { useSaveStatus } from "../saveStatus";
import { SafetyCard, TopicsCard } from "./AiPolicyGuards";
import { PiiCard } from "./AiPolicyPii";
import { useSafetyModel } from "./AiPolicySafetyModel";
import { Skeleton } from "./LiveState";
import { PageHead } from "./PageHead";
import { SaveError, SaveIndicator } from "./SaveFeedback";
import "../aiPolicy.css";

/** What every card gets: the current document and a way to save an edited copy. */
export interface PolicyEditor {
  policy: AiPolicy;
  saving: boolean;
  save: (next: AiPolicy) => void;
}

const TIE_OPTIONS: { value: TieAction; label: string }[] = [
  { value: "both", label: "Both answer" },
  { value: "default_agent", label: "Default agent" },
  { value: "higher_confidence", label: "More confident" },
];

const TIE_HINT: Record<TieAction, string> = {
  both: "The two closest agents answer side by side and the person picks one. Uses credits twice.",
  default_agent: "The default agent answers when two agents score about the same.",
  higher_confidence: "The higher-scoring agent answers, even by a small margin.",
};

const RETENTION_HINT: Record<RetractedRetention, string> = {
  none: "Withdrawn answers are discarded.",
  hash: "Only a fingerprint is kept, enough to prove what was withdrawn.",
  encrypted: "Kept encrypted for 30 days. Only people who can read the audit log can open it.",
};

/** Admin → AI policy: routing, personal data, topics, the safety model and retention. */
export function AiPolicySection({ api }: { api: RantaiApi }) {
  const [res, reload] = useResource(() => api.getAdminAiPolicy(), null);
  const [dto, setDto] = useState<AiPolicyDto | null>(null);
  const save = useSaveStatus();
  const safety = useSafetyModel(api);

  useEffect(() => {
    if (res.kind === "ready") setDto(res.data);
  }, [res]);

  const editor: PolicyEditor | null = dto
    ? {
        policy: dto.policy,
        saving: save.saving,
        save: (next) => {
          if (save.saving) return;
          void save
            .run(() => api.updateAdminAiPolicy({ policy: next, expectedVersion: dto.version }))
            .then((saved) => {
              if (saved) setDto(saved);
              // Someone else saved first: show their version; the error explains why.
              else reload();
            });
        },
      }
    : null;

  return (
    <>
      <PageHead
        title="AI policy"
        description="Choose which agent answers, and what people may send and receive."
        actions={<SaveIndicator state={save.state} />}
      />
      <SaveError message={save.error} onDismiss={save.dismissError} />
      {res.kind === "loading" && !dto ? (
        <Skeleton what="AI policy" />
      ) : res.kind === "error" && !dto ? (
        <div className="adm-alert" role="alert">
          <span>{failureCopy(res.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reload}>
            Retry
          </Button>
        </div>
      ) : editor && dto ? (
        <div className="aip">
          <RoutingCard api={api} editor={editor} />
          <PiiCard editor={editor} />
          <TopicsCard editor={editor} />
          <SafetyCard
            api={api}
            editor={editor}
            model={safety.model}
            onModelChange={safety.setModel}
          />
          <RetentionCard editor={editor} />
        </div>
      ) : null}
    </>
  );
}

function RoutingCard({ api, editor }: { api: RantaiApi; editor: PolicyEditor }) {
  const { policy, saving, save } = editor;
  const routing = policy.routing;
  const [agents] = useResource(() => api.listAgents(), null);
  const published: AgentDto[] =
    agents.kind === "ready" ? agents.data.data.filter((a) => a.publishedVersionId) : [];
  const setRouting = (change: Partial<AiPolicy["routing"]>) =>
    save({ ...policy, routing: { ...routing, ...change } });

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
                ...published
                  .filter((a) => a.intendedPurpose !== DEFAULT_JUST_CHAT_PURPOSE)
                  .map((a) => ({ value: a.id, label: a.name })),
              ]}
              onChange={(id) => setRouting({ defaultAgentId: id || null })}
            />
          }
        />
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
          <NumberField
            label="Tie margin"
            hint="Score gap at or below which two agents count as equally good."
            value={routing.tieMargin}
            disabled={saving}
            onCommit={(tieMargin) => setRouting({ tieMargin })}
          />
        </div>
      </details>
    </Card>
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

function RetentionCard({ editor }: { editor: PolicyEditor }) {
  const { policy, saving, save } = editor;
  return (
    <Card
      headingLevel="h2"
      title="Withdrawn answers"
      description="Withdrawn answers never go back to an agent. Choose what is kept for review."
    >
      <SettingsList label="Withdrawn answers">
        <SettingRow
          title="Keep"
          description={RETENTION_HINT[policy.retractedRetention]}
          control={
            <Segmented<RetractedRetention>
              label="What to keep of withdrawn answers"
              value={policy.retractedRetention}
              options={[
                { value: "none", label: "Nothing" },
                { value: "hash", label: "Fingerprint" },
                { value: "encrypted", label: "Encrypted copy" },
              ]}
              onChange={(retractedRetention) => {
                if (!saving) save({ ...policy, retractedRetention });
              }}
            />
          }
        />
      </SettingsList>
    </Card>
  );
}
