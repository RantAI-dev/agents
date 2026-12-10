import { Button, Card } from "@rantai/ui";
import { useEffect, useId, useState } from "react";
import {
  MAX_ORG_INSTRUCTIONS_CHARS,
  followSaved,
  instructionsLength,
  isDirty,
  normalizeInstructions,
} from "../orgInstructions";
import type { PolicyEditor } from "./AiPolicySection";

const COUNT = new Intl.NumberFormat("en");

/**
 * Admin → AI policy → Organization instructions. Unlike the other cards it saves on an explicit
 * Save: a long text must not create a policy version per keystroke, and a draft survives someone
 * else saving first.
 */
// Examples of what the instructions are for: language, tone, company facts, brand.
const PLACEHOLDER = [
  "Answer in formal Bahasa Indonesia unless the person writes in English.",
  "We are PT Contoh, a logistics company. Our customers are shipping managers.",
  "Keep answers short and skip greetings.",
  "In documents and slides, use our brand colours: navy #1B2A4A and orange #F28C28.",
].join("\n");

export function InstructionsCard({ editor }: { editor: PolicyEditor }) {
  const { policy, saving, save } = editor;
  const saved = policy.instructions?.text ?? "";
  const [state, setState] = useState({ draft: saved, base: saved, stale: false });
  const hintId = useId();

  useEffect(() => {
    setState((s) => followSaved(s.draft, s.base, saved));
  }, [saved]);

  const length = instructionsLength(state.draft);
  const over = length > MAX_ORG_INSTRUCTIONS_CHARS;
  const dirty = isDirty(state.draft, saved);

  return (
    <Card
      headingLevel="h2"
      title="Organization instructions"
      description="Every agent follows these in every chat. Don't include secrets: people can ask an agent to repeat them. To block content, use the guardrails below."
    >
      <label className="field aip-instructions">
        <span className="sr-only">Organization instructions</span>
        <textarea
          className="field__input"
          rows={7}
          placeholder={PLACEHOLDER}
          value={state.draft}
          aria-invalid={over}
          aria-describedby={hintId}
          onChange={(e) => {
            const draft = e.target.value;
            setState((s) => ({ ...s, draft }));
          }}
        />
        <span id={hintId} className="aip-instructions__foot">
          <span className="aip-instructions__note" role={state.stale ? "status" : undefined}>
            {state.stale
              ? "Someone else saved new instructions. Saving replaces them with yours."
              : "Applies to Just Chat, Knowledge Chat and every agent people build."}
          </span>
          <span className="aip-instructions__count" data-over={over || undefined}>
            {COUNT.format(length)} / {COUNT.format(MAX_ORG_INSTRUCTIONS_CHARS)}
          </span>
        </span>
      </label>
      {dirty ? (
        <div className="aip-sub__actions">
          <Button
            size="sm"
            variant="ghost"
            disabled={saving}
            onClick={() => setState({ draft: saved, base: saved, stale: false })}
          >
            Discard
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={saving || over}
            onClick={() =>
              save({ ...policy, instructions: { text: normalizeInstructions(state.draft) } })
            }
          >
            {saving ? "Saving…" : "Save instructions"}
          </Button>
        </div>
      ) : null}
    </Card>
  );
}
