import { Button } from "@rantai/ui";
import { Row, Section, ToggleRow } from "../Row";

export function PersonalizationPane() {
  return (
    <>
      <Section title="Instructions" description="RantAI keeps these in mind across your chats.">
        <textarea
          className="field__area"
          aria-label="Instructions for RantAI"
          defaultValue="Prefer concise answers and clear examples."
        />
      </Section>
      <Section title="Memory">
        <ToggleRow
          label="Reference past chats"
          description="Let RantAI look up relevant earlier chats when it helps."
          defaultOn
        />
        <ToggleRow
          label="Learn from chats"
          description="Save useful context and preferences. Incognito chats are never used."
          defaultOn
        />
        <Row label="Saved memories" description="See, edit, or remove what RantAI remembers.">
          <Button size="sm">Manage</Button>
        </Row>
      </Section>
    </>
  );
}

export function CapabilitiesPane() {
  return (
    <>
      <Section title="Prisms and files">
        <ToggleRow
          label="Prisms"
          description="Open pages, decks, and documents in their own canvas next to chat."
          defaultOn
        />
        <ToggleRow
          label="Charts and diagrams"
          description="Show charts and diagrams right inside answers."
          defaultOn
        />
        <ToggleRow
          label="Create files"
          description="Make downloadable documents, slides, and spreadsheets."
          defaultOn
        />
      </Section>
      <Section title="Tools">
        <ToggleRow
          label="Suggest tools"
          description="Let RantAI suggest a connected tool when it can help."
          defaultOn
        />
      </Section>
    </>
  );
}

export function NotificationsPane() {
  return (
    <>
      <Section title="In the app">
        <ToggleRow
          label="Finished responses"
          description="When a long answer or Prism is ready."
          defaultOn
        />
        <ToggleRow
          label="Scheduled agents"
          description="When a scheduled run finishes or needs your approval."
          defaultOn
        />
      </Section>
      <Section title="Email">
        <ToggleRow
          label="Mentions and replies"
          description="When someone mentions you or replies to your comment."
          defaultOn
        />
        <ToggleRow
          label="Shared with you"
          description="When a teammate shares a Prism with you."
          defaultOn={false}
        />
      </Section>
    </>
  );
}

export function PrivacyPane() {
  return (
    <>
      <Section title="Your data" description="Chats, files, and Prisms stay inside your workspace.">
        <ToggleRow
          label="Help improve models"
          description="Off by default. Incognito chats are never included."
          defaultOn={false}
        />
      </Section>
      <Section>
        <Row label="Export data" description="Download your chats, memory, and profile.">
          <Button size="sm">Export</Button>
        </Row>
        <Row label="Shared links" description="Review chats and Prisms you've shared.">
          <Button size="sm">Manage</Button>
        </Row>
      </Section>
    </>
  );
}
