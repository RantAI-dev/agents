import type { MemoryDto, PersonalizationDto } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { LiveNote, Row, Section, ToggleRow } from "../Row";
import {
  DEFAULT_PERSONALIZATION,
  addMemory,
  personalizationPatch,
  removeMemory,
  savePersonalization,
} from "../personalization";

function MemoryList({ api, enabled }: { api: RantaiApi; enabled: boolean }) {
  const [resource] = useResource(() => api.listMemories(), api);
  const [items, setItems] = useState<MemoryDto[] | null>(null);
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (resource.kind === "ready") setItems(resource.data.data);
  }, [resource]);

  if (resource.kind === "loading") return <LiveNote>Loading saved memories…</LiveNote>;
  if (resource.kind === "error") return <LiveNote>{failureCopy(resource.reason)}</LiveNote>;
  const list = items ?? [];

  const run = async (change: () => Promise<MemoryDto[]>) => {
    try {
      setItems(await change());
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    }
  };

  return (
    <>
      {list.length === 0 ? <LiveNote>RantAI hasn't saved any memories yet.</LiveNote> : null}
      <ul className="mem-list">
        {list.map((m) => (
          <li key={m.id} className="mem-item">
            <span>{m.content}</span>
            <Button
              size="sm"
              variant="ghost"
              iconOnly
              aria-label="Forget this memory"
              icon={<Icon name="x" size={14} />}
              onClick={() => void run(() => removeMemory(api, list, m.id))}
            />
          </li>
        ))}
      </ul>
      <form
        className="mem-add"
        onSubmit={(event) => {
          event.preventDefault();
          const text = draft;
          setDraft("");
          void run(() => addMemory(api, list, text));
        }}
      >
        <input
          className="field__input"
          aria-label="Add a memory"
          placeholder={enabled ? "Add something RantAI should remember" : "Memory is turned off"}
          value={draft}
          disabled={!enabled}
          onChange={(event) => setDraft(event.target.value)}
        />
        <Button type="submit" size="sm" disabled={!enabled || draft.trim().length === 0}>
          Add
        </Button>
      </form>
      {error ? <LiveNote tone="danger">{error}</LiveNote> : null}
    </>
  );
}

export function PersonalizationPane({ api }: { api: RantaiApi }) {
  const [resource] = useResource(() => api.getPersonalization(), api);
  const [saved, setSaved] = useState<PersonalizationDto>(DEFAULT_PERSONALIZATION);
  const [draft, setDraft] = useState<PersonalizationDto>(DEFAULT_PERSONALIZATION);
  const [status, setStatus] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (resource.kind !== "ready") return;
    setSaved(resource.data);
    setDraft(resource.data);
  }, [resource]);

  const ready = resource.kind === "ready";
  const dirty = Object.keys(personalizationPatch(saved, draft)).length > 0;
  const edit = (change: Partial<PersonalizationDto>) => {
    setDraft((d) => ({ ...d, ...change }));
    setStatus(null);
  };

  const save = async () => {
    setSaving(true);
    try {
      const next = await savePersonalization(api, saved, draft);
      setSaved(next);
      setDraft(next);
      setStatus("Saved");
    } catch (err) {
      setStatus(failureOf(err).message);
    } finally {
      setSaving(false);
    }
  };

  return (
    <>
      <Section title="Instructions" description="RantAI keeps these in mind across your chats.">
        <label className="field">
          <span className="field__label">What you do</span>
          <input
            className="field__input"
            placeholder="e.g. Contract lawyer"
            value={draft.displayRole}
            disabled={!ready}
            onChange={(event) => edit({ displayRole: event.target.value })}
          />
        </label>
        <textarea
          className="field__area"
          aria-label="Instructions for RantAI"
          placeholder="Prefer concise answers and clear examples."
          value={draft.stylePreferences}
          disabled={!ready}
          onChange={(event) => edit({ stylePreferences: event.target.value })}
        />
        <div className="s-actions">
          {resource.kind === "error" ? <LiveNote>{failureCopy(resource.reason)}</LiveNote> : null}
          {resource.kind === "loading" ? <LiveNote>Loading your preferences…</LiveNote> : null}
          {status ? <LiveNote>{status}</LiveNote> : null}
          <Button
            size="sm"
            variant="primary"
            disabled={!ready || !dirty || saving}
            onClick={() => void save()}
          >
            {saving ? "Saving…" : "Save"}
          </Button>
        </div>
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
          checked={draft.memoryEnabled}
          disabled={!ready}
          onChange={(memoryEnabled) => edit({ memoryEnabled })}
        />
        <ToggleRow
          label="Sensitive topics"
          description="Allow memory to keep health, money, and other personal details."
          checked={draft.sensitiveTopicsEnabled}
          disabled={!ready}
          onChange={(sensitiveTopicsEnabled) => edit({ sensitiveTopicsEnabled })}
        />
        <Row label="Saved memories" description="See or remove what RantAI remembers." />
        <MemoryList api={api} enabled={saved.memoryEnabled} />
      </Section>
    </>
  );
}
