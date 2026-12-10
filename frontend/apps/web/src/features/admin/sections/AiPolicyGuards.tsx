import type { GuardMode, SafetyModelDto, Strictness, UnavailableAction } from "@rantai/api-client";
import {
  Button,
  Card,
  Icon,
  Segmented,
  SelectMenu,
  SettingRow,
  SettingsList,
  Switch,
} from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import {
  MODE_OPTIONS,
  SAFETY_LABEL,
  removeTopic,
  setSafetyRule,
  topicIdFrom,
  upsertTopic,
} from "../aiPolicy";
import { TopicModal } from "./AiPolicyModals";
import { SafetyModelRow } from "./AiPolicySafetyModel";
import type { PolicyEditor } from "./AiPolicySection";

const MODE_HINT: Record<GuardMode, string> = {
  off: "Not checked.",
  monitor: "Logged in the audit log, never blocked. Use it to see what enforcing would catch.",
  enforce: "Blocked, and the person sees why.",
};

/** Topics the organization rules out, checked by the same call that routes each message. */
export function TopicsCard({ editor }: { editor: PolicyEditor }) {
  const { policy, saving, save } = editor;
  const topics = policy.topics;
  const [editing, setEditing] = useState<{ index: number | null } | null>(null);
  const setTopics = (change: Partial<typeof topics>) =>
    save({ ...policy, topics: { ...topics, ...change } });

  return (
    <Card
      headingLevel="h2"
      title="Blocked topics"
      description="Subjects agents must not discuss here, described in plain words."
    >
      <SettingsList label="Blocked topics">
        <SettingRow
          title="Mode"
          description={MODE_HINT[topics.mode]}
          control={
            <Segmented<GuardMode>
              label="Blocked topics mode"
              value={topics.mode}
              options={MODE_OPTIONS}
              onChange={(mode) => setTopics({ mode })}
            />
          }
        />
        <SettingRow
          title="Catch prompt injection"
          description="Flag messages that try to override the agent's instructions."
          control={
            <Switch
              checked={topics.injectionCheck}
              disabled={saving}
              label="Catch prompt injection"
              onCheckedChange={(injectionCheck) => setTopics({ injectionCheck })}
            />
          }
        />
      </SettingsList>

      <div className="aip-sub">
        <div className="aip-sub__head">
          <h3 className="aip-sub__title">Topics</h3>
          <div className="aip-sub__actions">
            <Button
              size="sm"
              icon={<Icon name="plus" size={14} />}
              onClick={() => setEditing({ index: null })}
            >
              Add topic
            </Button>
          </div>
        </div>
        {topics.denyTopics.length === 0 ? (
          <p className="aip-empty">
            No topics yet. For example: our pricing negotiations with clients.
          </p>
        ) : (
          <ul className="aip-list">
            {topics.denyTopics.map((t, i) => (
              <li key={t.id} className="aip-row">
                <span className="aip-ident">
                  <b>{t.description}</b>
                  <span>
                    {t.examples.length > 0
                      ? `${t.examples.length} example${t.examples.length === 1 ? "" : "s"} · `
                      : ""}
                    <span className="rai-mono">deny_topic:{t.id}</span>
                  </span>
                </span>
                <span className="aip-row__actions">
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={saving}
                    onClick={() => setEditing({ index: i })}
                  >
                    Edit
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    iconOnly
                    aria-label={`Remove ${t.description}`}
                    disabled={saving}
                    icon={<Icon name="trash" size={14} />}
                    onClick={() => save(removeTopic(policy, i))}
                  />
                </span>
              </li>
            ))}
          </ul>
        )}
      </div>

      <TopicModal
        open={editing !== null}
        initial={editing?.index != null ? topics.denyTopics[editing.index] : undefined}
        onClose={() => setEditing(null)}
        onSave={(description, examples) => {
          const index = editing?.index ?? null;
          const current = index === null ? undefined : topics.denyTopics[index];
          const taken = topics.denyTopics.filter((_, i) => i !== index).map((t) => t.id);
          const id = current?.id ?? topicIdFrom(description, taken);
          save(upsertTopic(policy, index, { id, description, examples }));
          setEditing(null);
        }}
      />
    </Card>
  );
}

/** Which safety model runs, and the categories it checks; inert when none is installed. */
export function SafetyCard({
  api,
  editor,
  model,
  onModelChange,
}: {
  api: RantaiApi;
  editor: PolicyEditor;
  /** `null` until loaded, or when the endpoint settings couldn't be read. */
  model: SafetyModelDto | null;
  onModelChange: (next: SafetyModelDto) => void;
}) {
  const { policy, saving, save } = editor;
  const installed = model ? model.source !== "none" : true;
  return (
    <Card
      headingLevel="h2"
      title="General safety"
      description="A safety model checks prompts and answers for harmful content. Answers stream straight away and are withdrawn if they fail."
    >
      {model ? <SafetyModelRow api={api} model={model} onChange={onModelChange} /> : null}
      <div className="adm-tbl-wrap" data-inert={installed ? undefined : "true"}>
        <table className="adm-tbl aip-tbl">
          <thead>
            <tr>
              <th scope="col">Category</th>
              <th scope="col">Mode</th>
              <th scope="col">Sensitivity</th>
            </tr>
          </thead>
          <tbody>
            {policy.safety.categories.map((r) => (
              <tr key={r.category}>
                <td className="adm-tbl__lead">
                  <b>{SAFETY_LABEL[r.category]}</b>
                </td>
                <td>
                  <SelectMenu<GuardMode>
                    ariaLabel={`${SAFETY_LABEL[r.category]} mode`}
                    variant="inline"
                    disabled={saving}
                    value={r.mode}
                    options={MODE_OPTIONS}
                    onChange={(mode) => save(setSafetyRule(policy, r.category, { mode }))}
                  />
                </td>
                <td>
                  <SelectMenu<Strictness>
                    ariaLabel={`${SAFETY_LABEL[r.category]} sensitivity`}
                    variant="inline"
                    disabled={saving || r.mode === "off"}
                    value={r.strictness}
                    options={[
                      { value: "strict", label: "Strict", hint: "Also catches borderline content" },
                      { value: "loose", label: "Loose", hint: "Only clearly harmful content" },
                    ]}
                    onChange={(strictness) =>
                      save(setSafetyRule(policy, r.category, { strictness }))
                    }
                  />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <SettingsList label="When the safety model is down">
        <SettingRow
          title="If the safety model can't be reached"
          description={
            policy.safety.onUnavailable === "block"
              ? "Messages are stopped until it's back. Safer, but chat pauses during an outage."
              : "Messages go through unchecked, and each one is recorded in the audit log."
          }
          control={
            <Segmented<UnavailableAction>
              label="If the safety model can't be reached"
              value={policy.safety.onUnavailable}
              options={[
                { value: "block", label: "Stop messages" },
                { value: "allow", label: "Let through" },
              ]}
              onChange={(onUnavailable) => {
                if (!saving) save({ ...policy, safety: { ...policy.safety, onUnavailable } });
              }}
            />
          }
        />
      </SettingsList>
    </Card>
  );
}
