// The builder's AI step: send the request and the current draft to `POST /v1/agents/draft`, merge
// what comes back, and diff it so the user sees every field the model touched. Offline, the
// deterministic rules in `buildRequest.ts` stand in so the builder never dead-ends.

import type { AgentDraftPayload, RantaiApi } from "@rantai/api-client";
import type { PixelGlyph } from "@rantai/ui";
import {
  type AgentDraft,
  DEFAULT_JUST_CHAT_PURPOSE,
  DEFAULT_KNOWLEDGE_CHAT_PURPOSE,
  asAnswerLength,
} from "./agentDraft";
import { type DraftChange, applyBuildRequest } from "./buildRequest";

export function toDraftPayload(draft: AgentDraft): AgentDraftPayload {
  return {
    name: draft.name,
    description: draft.description,
    modelId: draft.modelId,
    systemPrompt: draft.systemPrompt,
    openingQuestions: [...draft.openingQuestions],
    answerLength: draft.answerLength,
    citeSources: draft.citeSources,
    onlyFromSources: draft.onlyFromSources,
  };
}

export function mergeDraftPayload(draft: AgentDraft, payload: AgentDraftPayload): AgentDraft {
  return {
    ...draft,
    name: payload.name,
    description: payload.description,
    modelId: payload.modelId || draft.modelId,
    systemPrompt: payload.systemPrompt,
    openingQuestions: [...payload.openingQuestions],
    answerLength: asAnswerLength(payload.answerLength),
    citeSources: payload.citeSources,
    onlyFromSources: payload.onlyFromSources,
  };
}

const onOff = (v: boolean) => (v ? "on" : "off");
const clip = (s: string) => (s.length > 60 ? `${s.slice(0, 57)}…` : s);

/** Field-by-field difference, in the same shape the rules-based Build panel shows. */
/**
 * Applies what the model changed between `asked` and `answer` to the draft as it is now. A field
 * the person edited while the model was thinking keeps their version.
 */
export function mergeDraft(asked: AgentDraft, answer: AgentDraft, now: AgentDraft): AgentDraft {
  const untouched = (Object.keys(answer) as (keyof AgentDraft)[]).filter(
    (key) => now[key] === asked[key],
  );
  return { ...now, ...Object.fromEntries(untouched.map((key) => [key, answer[key]])) };
}

export function diffDrafts(before: AgentDraft, after: AgentDraft): DraftChange[] {
  const out: DraftChange[] = [];
  const text = (label: string, a: string, b: string) => {
    if (a !== b) out.push({ label, from: clip(a), to: clip(b) });
  };
  text("Name", before.name, after.name);
  text("Description", before.description, after.description);
  text("Model", before.modelId, after.modelId);
  text("Instructions", before.systemPrompt, after.systemPrompt);
  text("Answer length", before.answerLength, after.answerLength);
  if (before.citeSources !== after.citeSources)
    out.push({
      label: "Cite sources",
      from: onOff(before.citeSources),
      to: onOff(after.citeSources),
    });
  if (before.onlyFromSources !== after.onlyFromSources)
    out.push({
      label: "Only from sources",
      from: onOff(before.onlyFromSources),
      to: onOff(after.onlyFromSources),
    });
  if (before.openingQuestions.join("\n") !== after.openingQuestions.join("\n"))
    out.push({
      label: "Opening questions",
      from: String(before.openingQuestions.length),
      to: String(after.openingQuestions.length),
    });
  return out;
}

export interface AiDraftResult {
  draft: AgentDraft;
  changes: DraftChange[];
  summary: string;
  /** `ai` when the model drafted it, `rules` for the server's or this file's fallback. */
  source: "ai" | "rules" | "offline";
}

/** Never rejects: a failed request falls back to the local rules and says so. */
export async function draftWithAi(
  api: RantaiApi,
  draft: AgentDraft,
  prompt: string,
): Promise<AiDraftResult> {
  try {
    const res = await api.draftAgent({ prompt, currentDraft: toDraftPayload(draft) });
    const next = mergeDraftPayload(draft, res.draft);
    return {
      draft: next,
      changes: diffDrafts(draft, next),
      summary: res.summary,
      source: res.usedLlm ? "ai" : "rules",
    };
  } catch {
    const local = applyBuildRequest(draft, prompt);
    return {
      draft: local.draft,
      changes: local.changes,
      summary: "The assistant is offline, so I applied the change directly.",
      source: "offline",
    };
  }
}

const GLYPH_RULES: ReadonlyArray<[RegExp, PixelGlyph]> = [
  [/\b(polic|contract|legal|compliance|security|risk)/i, "shield"],
  [/\b(web|site|landing|page|design|browser)/i, "browser"],
  [/\b(slide|deck|presentation|report)/i, "slides"],
  [/\b(workflow|pipeline|triage|automat|ticket)/i, "workflow"],
  [/\b(research|search|market|news|global)/i, "globe"],
];

/** A stable pixel glyph from the agent's own words, so the same agent always wears the same tile. */
export function agentGlyph(agent: {
  name: string;
  description: string;
  intendedPurpose?: string;
}): PixelGlyph {
  if (agent.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE) return "globe";
  if (agent.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE) return "mascot";
  const text = `${agent.name} ${agent.description}`;
  return GLYPH_RULES.find(([re]) => re.test(text))?.[1] ?? "mascot";
}
