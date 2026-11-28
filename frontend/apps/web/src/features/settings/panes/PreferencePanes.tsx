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
    return <LiveNote tone="danger">{state.error ?? "Couldn't save. Try again."}</LiveNote>;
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
      <Section title="In the app">
        <Toggles
          state={state}
          items={[
            {
              key: "notifyFinished",
              label: "Finished responses",
              description: "When a long answer or Prism is ready.",
            },
            {
              key: "notifyScheduled",
              label: "Scheduled agents",
              description: "When a scheduled run finishes or needs your approval.",
            },
          ]}
        />
      </Section>
      <Section title="Email">
        <Toggles
          state={state}
          items={[
            {
              key: "emailMentions",
              label: "Mentions and replies",
              description: "When someone mentions you or replies to your comment.",
            },
            {
              key: "emailShared",
              label: "Shared with you",
              description: "When a teammate shares a Prism with you.",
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
      <Section title="Your data" description="Chats, files, and Prisms stay inside your workspace.">
        <Toggles
          state={state}
          items={[
            {
              key: "improveModels",
              label: "Help improve models",
              description: "Off by default. Incognito chats are never included.",
            },
          ]}
        />
      </Section>
      <PrefsNote state={state} />
    </>
  );
}
