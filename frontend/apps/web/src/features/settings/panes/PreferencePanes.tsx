import { Button } from "@rantai/ui";
import type { RantaiApi } from "../../../lib/api";
import { LiveNote, Section, ToggleRow } from "../Row";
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
  return (
    <>
      <Section
        title="Your data"
        description="Incognito chats are excluded from memory and search indexing. Workspace retention is managed by your administrator."
      >
        <Toggles
          state={state}
          items={[
            {
              key: "improveModels",
              label: "Record opt-in preference for model improvement",
              description:
                "Off by default. Stored on your workspace profile; Incognito chats are never included.",
            },
          ]}
        />
      </Section>
      <PrefsNote state={state} />
    </>
  );
}
