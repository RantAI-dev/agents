import type { ConsentEventDto, GovernancePolicyDto } from "@rantai/api-client";
import { Badge, Button } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureOf } from "../../../lib/resource";
import { DefaultImageModelSection } from "../../images/DefaultImageModel";
import { LiveNote, Row, Section, ToggleRow } from "../Row";
import { type BooleanPreference, type PreferencesState, usePreferences } from "../preferences";

export { PersonalizationPane } from "./PersonalizationPane";

interface ToggleSpec {
  key: BooleanPreference;
  label: string;
  description: string;
}

/** Status line shared by every pane that saves on toggle. */
export function PrefsNote({ state }: { state: PreferencesState }) {
  if (state.status === "error") {
    return (
      <div className="s-form__actions">
        <LiveNote tone="danger">{state.error ?? "Couldn't save. Try again."}</LiveNote>
        {!state.ready ? (
          <Button size="sm" variant="ghost" onClick={state.retry}>
            Retry
          </Button>
        ) : null}
      </div>
    );
  }
  if (!state.ready) return <LiveNote>Loading your settings…</LiveNote>;
  if (state.status === "saving") return <LiveNote>Saving…</LiveNote>;
  if (state.status === "saved") return <LiveNote>Saved</LiveNote>;
  return null;
}

function Toggles({ state, items }: { state: PreferencesState; items: readonly ToggleSpec[] }) {
  return (
    <>
      {items.map((t) => (
        <ToggleRow
          key={t.key}
          label={t.label}
          description={t.description}
          checked={state.prefs[t.key]}
          disabled={!state.ready}
          onChange={(on) => state.set(t.key, on)}
        />
      ))}
    </>
  );
}

export function CapabilitiesPane({ api }: { api: RantaiApi }) {
  const state = usePreferences(api);
  return (
    <>
      <Section title="Prisms and files">
        <Toggles
          state={state}
          items={[
            {
              key: "prisms",
              label: "Prisms",
              description: "Open pages, decks, and documents in their own canvas next to chat.",
            },
            {
              key: "charts",
              label: "Charts and diagrams",
              description: "Show charts and diagrams right inside answers.",
            },
            {
              key: "createFiles",
              label: "Create files",
              description: "Make downloadable documents, slides, and spreadsheets.",
            },
          ]}
        />
      </Section>
      <DefaultImageModelSection api={api} />
      <Section title="Tools">
        <Toggles
          state={state}
          items={[
            {
              key: "suggestTools",
              label: "Suggest tools",
              description: "Let RantAI suggest a connected tool when it can help.",
            },
          ]}
        />
      </Section>
      <PrefsNote state={state} />
    </>
  );
}

export function NotificationsPane({ api }: { api: RantaiApi }) {
  const state = usePreferences(api);
  return (
    <>
      <Section
        title="In the app"
        description="Saved to your workspace profile. Delivery hooks activate as each notification channel is enabled for your workspace."
      >
        <Toggles
          state={state}
          items={[
            {
              key: "notifyFinished",
              label: "Finished responses",
              description: "Alert when a long answer or Prism finishes generating.",
            },
          ]}
        />
      </Section>
      <Section
        title="Email preferences"
        description="Stored for when outbound workspace email delivery is configured by your admin."
      >
        <Toggles
          state={state}
          items={[
            {
              key: "emailMentions",
              label: "Mentions and replies",
              description: "When someone mentions you or replies to a comment.",
            },
            {
              key: "emailShared",
              label: "Shared with you",
              description: "When a teammate shares a project, KB, or Prism with you.",
            },
          ]}
        />
      </Section>
      <PrefsNote state={state} />
    </>
  );
}

export function PrivacyPane({ api }: { api: RantaiApi }) {
  const state = usePreferences(api);
  const [policy, setPolicy] = useState<GovernancePolicyDto | null>(null);
  const [consents, setConsents] = useState<ConsentEventDto[]>([]);
  const [policyNote, setPolicyNote] = useState<{ text: string; tone: "muted" | "danger" } | null>(
    null,
  );
  const [savingPolicy, setSavingPolicy] = useState(false);

  useEffect(() => {
    let active = true;
    void Promise.allSettled([api.getGovernancePolicy(), api.listConsentHistory()]).then(
      ([pRes, cRes]) => {
        if (!active) return;
        if (pRes.status === "fulfilled") setPolicy(pRes.value);
        if (cRes.status === "fulfilled") setConsents(cRes.value.data);
      },
    );
    return () => {
      active = false;
    };
  }, [api]);

  const updatePolicy = (patch: Partial<GovernancePolicyDto>) => {
    if (!policy) return;
    setSavingPolicy(true);
    setPolicyNote(null);
    api
      .updateGovernancePolicy({
        ...(patch.chatRetentionDays !== undefined
          ? { chatRetentionDays: patch.chatRetentionDays }
          : {}),
        ...(patch.kbRetentionDays !== undefined ? { kbRetentionDays: patch.kbRetentionDays } : {}),
        ...(patch.enforceMfa !== undefined ? { enforceMfa: patch.enforceMfa } : {}),
        ...(patch.allowModelTrainingOptIn !== undefined
          ? { allowModelTrainingOptIn: patch.allowModelTrainingOptIn }
          : {}),
        ...(patch.monthlyBudgetUsd !== undefined
          ? { monthlyBudgetUsd: patch.monthlyBudgetUsd }
          : {}),
      })
      .then((next) => {
        setPolicy(next);
        setPolicyNote({ text: "Workspace policy saved.", tone: "muted" });
      })
      .catch((err) => setPolicyNote({ text: failureOf(err).message, tone: "danger" }))
      .finally(() => setSavingPolicy(false));
  };

  return (
    <>
      <Section
        title="Your data"
        description="Incognito chats are excluded from memory and search indexing. Changes to model training consent are audited."
      >
        <Toggles
          state={state}
          items={[
            {
              key: "improveModels",
              label: "Record opt-in preference for model improvement",
              description:
                policy && !policy.allowModelTrainingOptIn
                  ? "Disabled at the organization level by your workspace admin."
                  : "Off by default. Stored on your workspace profile; Incognito chats are never included.",
            },
          ]}
        />
      </Section>
      <PrefsNote state={state} />

      {policy ? (
        <Section
          title="Workspace governance policy"
          description={
            policy.canManagePolicy
              ? "Active retention and security rules for everyone in this workspace."
              : "Set by your workspace administrator."
          }
        >
          <Row
            label="Chat retention"
            description="Days before inactive threads become eligible for purge"
          >
            {policy.canManagePolicy ? (
              <input
                type="number"
                min={1}
                max={3650}
                className="field__input"
                aria-label="Chat retention days"
                style={{ width: 96 }}
                value={policy.chatRetentionDays}
                disabled={savingPolicy}
                onChange={(e) => {
                  const v = Number.parseInt(e.target.value, 10);
                  if (Number.isFinite(v) && v >= 1) updatePolicy({ chatRetentionDays: v });
                }}
              />
            ) : (
              <Badge tone="neutral">{policy.chatRetentionDays} days</Badge>
            )}
          </Row>
          <Row label="Knowledge Base retention" description="Days stored documents remain indexed">
            <Badge tone="neutral">{policy.kbRetentionDays} days</Badge>
          </Row>
          <ToggleRow
            label="Require 2FA (TOTP)"
            description="Require workspace members to enable two-factor authentication."
            checked={policy.enforceMfa}
            disabled={!policy.canManagePolicy || savingPolicy}
            onChange={(on) => updatePolicy({ enforceMfa: on })}
          />
          <ToggleRow
            label="Allow model improvement opt-in"
            description="Let members opt in to share non-incognito transcripts for model evaluation."
            checked={policy.allowModelTrainingOptIn}
            disabled={!policy.canManagePolicy || savingPolicy}
            onChange={(on) => updatePolicy({ allowModelTrainingOptIn: on })}
          />
          {policyNote ? <LiveNote tone={policyNote.tone}>{policyNote.text}</LiveNote> : null}
        </Section>
      ) : null}

      {consents.length > 0 ? (
        <Section title="Consent history">
          <table className="s-table">
            <thead>
              <tr>
                <th>Preference</th>
                <th>Choice</th>
                <th>Recorded</th>
              </tr>
            </thead>
            <tbody>
              {consents.slice(0, 8).map((ev) => (
                <tr key={ev.id}>
                  <td className="rai-mono">{ev.consentKind}</td>
                  <td>
                    <Badge tone={ev.granted ? "success" : "neutral"}>
                      {ev.granted ? "Opted in" : "Opted out"}
                    </Badge>
                  </td>
                  <td className="rai-muted">{new Date(ev.createdAt).toLocaleString()}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </Section>
      ) : null}
    </>
  );
}
