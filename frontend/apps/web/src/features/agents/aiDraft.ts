// The builder's AI step: send the request and the current draft to `POST /v1/agents/draft`, merge
// what comes back, and diff it so the user sees every field the model touched. Offline, the
// deterministic rules in `buildRequest.ts` stand in so the builder never dead-ends.

import type { AgentDraftPayload, RantaiApi } from "@rantai/api-client";
import type { PixelGlyph } from "@rantai/ui";
import { MODEL_OPTIONS } from "../workspace/data";
import {
  type AgentDraft,
  DEFAULT_JUST_CHAT_PURPOSE,
  DEFAULT_KNOWLEDGE_CHAT_PURPOSE,
  asAnswerLength,
} from "./agentDraft";
import { type DraftChange, applyBuildRequest, capitalize, onOff } from "./buildRequest";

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

const LINE = 60;
const clip = (s: string) => (s.length > LINE ? `${s.slice(0, LINE - 3)}…` : s);
const count = (n: number) => (n === 0 ? "None" : String(n));
const modelName = (id: string) => MODEL_OPTIONS.find((m) => m.id === id)?.label ?? id;

/**
 * Applies what the model changed between `asked` and `answer` to the draft as it is now. A field
 * the person edited while the model was thinking keeps their version.
 */
export function mergeDraft(asked: AgentDraft, answer: AgentDraft, now: AgentDraft): AgentDraft {
  const untouched = (Object.keys(answer) as (keyof AgentDraft)[]).filter(
    // Lists are new objects after a save, so they are compared by what they hold.
    (key) => JSON.stringify(now[key]) === JSON.stringify(asked[key]),
  );
  return { ...now, ...Object.fromEntries(untouched.map((key) => [key, answer[key]])) };
}

export interface BuildStep {
  before: AgentDraft;
  after: AgentDraft;
  /** What really changed, without the fields the person settled first. */
  changes: DraftChange[];
  /** Something the answer proposed was left out, so its own summary says too much. */
  partial: boolean;
}

/** The step an answer to `asked` takes from the draft as it is now; undo goes back through it. */
export function buildStep(asked: AgentDraft, answer: AgentDraft, now: AgentDraft): BuildStep {
  const after = mergeDraft(asked, answer, now);
  const changes = diffDrafts(now, after);
  return {
    before: now,
    after,
    changes,
    partial: changes.length < diffDrafts(asked, answer).length,
  };
}

/** Field-by-field difference, in the same shape the rules-based Build panel shows. */
export function diffDrafts(before: AgentDraft, after: AgentDraft): DraftChange[] {
  const out: DraftChange[] = [];
  const text = (label: string, a: string, b: string) => {
    if (a === b) return;
    // Two cut-off texts look the same side by side, so a long one only says that it changed.
    if (a && b.startsWith(a)) {
      out.push({ label, from: "", to: `+ ${clip(b.slice(a.length).trim())}` });
      return;
    }
    const long = a.length > LINE || b.length > LINE;
    if (long && a && b) out.push({ label, from: "", to: "Rewritten" });
    else out.push({ label, from: clip(a), to: clip(b) });
  };
  text("Name", before.name, after.name);
  text("Description", before.description, after.description);
  text("Model", modelName(before.modelId), modelName(after.modelId));
  text("Instructions", before.systemPrompt, after.systemPrompt);
  text("Answer length", capitalize(before.answerLength), capitalize(after.answerLength));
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
  if (before.openingQuestions.join("\n") !== after.openingQuestions.join("\n")) {
    const [from, to] = [
      count(before.openingQuestions.length),
      count(after.openingQuestions.length),
    ];
    out.push({
      label: "Opening questions",
      ...(from === to ? { from: "", to: "Rewritten" } : { from, to }),
    });
  }
  if (before.memoryEnabled !== after.memoryEnabled)
    out.push({
      label: "Memory",
      from: onOff(before.memoryEnabled),
      to: onOff(after.memoryEnabled),
    });
  text("Risk tier", capitalize(before.riskTier), capitalize(after.riskTier));
  text("Refused topics", before.refusedTopics, after.refusedTopics);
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
