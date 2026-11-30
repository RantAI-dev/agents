import type { PersonalizationDto } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../../lib/api";
import { failureCopy, failureOf, useResource } from "../../../lib/resource";
import { LiveNote, Row, Section, ToggleRow } from "../Row";
import {
  DEFAULT_PERSONALIZATION,
  personalizationPatch,
  savePersonalization,
} from "../personalization";
import { MemoryStudioView } from "./MemoryStudioView";

export function PersonalizationPane({
  api,
  initialMemoryOpen = false,
}: {
  api: RantaiApi;
  initialMemoryOpen?: boolean;
}) {
  const [resource] = useResource(() => api.getPersonalization(), api);
  const [saved, setSaved] = useState<PersonalizationDto>(DEFAULT_PERSONALIZATION);
  const [draft, setDraft] = useState<PersonalizationDto>(DEFAULT_PERSONALIZATION);
  const [status, setStatus] = useState<string | null>(null);
  const [memStatus, setMemStatus] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [viewingMemory, setViewingMemory] = useState(initialMemoryOpen);

  useEffect(() => {
    if (initialMemoryOpen) setViewingMemory(true);
  }, [initialMemoryOpen]);

  useEffect(() => {
    if (resource.kind !== "ready") return;
    setSaved(resource.data);
    setDraft(resource.data);
  }, [resource]);

  if (viewingMemory) {
    return (
      <MemoryStudioView
        api={api}
        enabled={saved.memoryEnabled}
        onBack={() => setViewingMemory(false)}
      />
    );
  }

  const ready = resource.kind === "ready";
  const dirty = Object.keys(personalizationPatch(saved, draft)).length > 0;
  const edit = (change: Partial<PersonalizationDto>) => {
    setDraft((d) => ({ ...d, ...change }));
    setStatus(null);
  };

  /** Memory switches save immediately so users never lose toggle changes below the Save button. */
  const toggleMemoryPref = async (change: Partial<PersonalizationDto>) => {
    const prev = saved;
    const nextDraft = { ...draft, ...change };
    setDraft(nextDraft);
    setSaved((s) => ({ ...s, ...change }));
    setMemStatus("Saving…");
    try {
      const updated = await savePersonalization(api, prev, { ...prev, ...change });
      setSaved(updated);
      setDraft((cur) => ({
        ...cur,
        referencePastChatsEnabled: updated.referencePastChatsEnabled,
        memoryEnabled: updated.memoryEnabled,
        memoryPaused: updated.memoryPaused,
        sensitiveTopicsEnabled: updated.sensitiveTopicsEnabled,
      }));
      setMemStatus("Saved");
    } catch (err) {
      setSaved(prev);
      setDraft((cur) => ({
        ...cur,
        referencePastChatsEnabled: prev.referencePastChatsEnabled,
        memoryEnabled: prev.memoryEnabled,
        memoryPaused: prev.memoryPaused,
        sensitiveTopicsEnabled: prev.sensitiveTopicsEnabled,
      }));
      setMemStatus(failureOf(err).message);
    }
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
        <div className="mem-editor__grid">
          <label className="field">
            <span className="field__label">What should RantAI call you?</span>
            <input
              className="field__input"
              placeholder="e.g. Shiro"
              value={draft.nickname}
              disabled={!ready}
              onChange={(event) => edit({ nickname: event.target.value })}
            />
          </label>
          <label className="field">
            <span className="field__label">What you do</span>
            <input
              className="field__input"
              placeholder="e.g. AI Architect"
              value={draft.displayRole}
              disabled={!ready}
              onChange={(event) => edit({ displayRole: event.target.value })}
            />
          </label>
        </div>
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
          label="Search and reference past chats"
          description="Let RantAI search relevant earlier non-incognito chats and link sources."
          checked={draft.referencePastChatsEnabled}
          disabled={!ready}
          onChange={(referencePastChatsEnabled) =>
            void toggleMemoryPref({ referencePastChatsEnabled })
          }
        />
        <ToggleRow
          label="Generate memory from chats"
          description="Remember useful context across You, Topics, Areas, People, and Projects. Incognito chats are never used."
          checked={draft.memoryEnabled}
          disabled={!ready}
          onChange={(memoryEnabled) => void toggleMemoryPref({ memoryEnabled })}
        />
        <ToggleRow
          label="Pause learning new memories"
          description="Keep existing memories active without auto-generating new ones."
          checked={draft.memoryPaused}
          disabled={!ready || !draft.memoryEnabled}
          onChange={(memoryPaused) => void toggleMemoryPref({ memoryPaused })}
        />
        <ToggleRow
          label="Sensitive topics"
          description="Allow memory to store health, finance, and other sensitive personal details."
          checked={draft.sensitiveTopicsEnabled}
          disabled={!ready}
          onChange={(sensitiveTopicsEnabled) => void toggleMemoryPref({ sensitiveTopicsEnabled })}
        />
        {memStatus ? <LiveNote>{memStatus}</LiveNote> : null}
        <Row
          label="RantAI's memory"
          description="View, edit, pin, or tell RantAI what to change across You, Topics, Areas, People, and Projects."
        >
          <Button
            size="sm"
            variant="ghost"
            icon={<Icon name="chevron-right" size={14} />}
            onClick={() => setViewingMemory(true)}
          >
            View &amp; edit
          </Button>
        </Row>
      </Section>
    </>
  );
}
