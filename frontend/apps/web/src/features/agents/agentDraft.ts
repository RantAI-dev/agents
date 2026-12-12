// The agent being built or edited, kept local until the user saves; plus the pure rules the
// builder chat and the editor's Build panel apply to it.
import { DEFAULT_MODEL_ID, normalizeModelId } from "../workspace/data";

import type {
  AgentDto,
  CreateAgentRequest,
  McpServerDto,
  RiskTier,
  UpdateAgentRequest,
} from "@rantai/api-client";

export type AnswerLength = "short" | "balanced" | "thorough";

export interface AgentDraft {
  name: string;
  description: string;
  intendedPurpose: string;
  modelId: string;
  systemPrompt: string;
  openingQuestions: string[];
  kbIds: string[];
  toolIds: string[];
  pipelineIds: string[];
  citeSources: boolean;
  onlyFromSources: boolean;
  riskTier: RiskTier;
  memoryEnabled: boolean;
  answerLength: AnswerLength;
  refusedTopics: string;
  /** Example prompts, ideally in Bahasa Indonesia and English, that Auto matches turns against. */
  routeExamples: string[];
  /** Whether Auto may pick this agent; off means it only answers when someone names it. */
  routable: boolean;
}

/** The server accepts at most this many example prompts (`routeExamples`). */
export const MAX_ROUTE_EXAMPLES = 8;

export const RISK_TIERS: readonly RiskTier[] = ["low", "medium", "high"];
export const ANSWER_LENGTHS: readonly AnswerLength[] = ["short", "balanced", "thorough"];
export const PROMPT_VARIABLES = ["{{user_name}}", "{{today}}", "{{project}}"] as const;

export const DEFAULT_JUST_CHAT_PURPOSE = "default:just-chat";
export const DEFAULT_KNOWLEDGE_CHAT_PURPOSE = "default:knowledge-chat";

/** True for the two workspace defaults (`Just Chat` and `Knowledge Chat`) provisioned per tenant. */
export function isBuiltInDefaultAgent(agent: Pick<AgentDto, "intendedPurpose">): boolean {
  return (
    agent.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE ||
    agent.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE
  );
}

export function emptyDraft(): AgentDraft {
  return {
    name: "",
    description: "",
    intendedPurpose: "",
    modelId: DEFAULT_MODEL_ID,
    systemPrompt: "",
    openingQuestions: [],
    kbIds: [],
    toolIds: [],
    pipelineIds: [],
    citeSources: false,
    onlyFromSources: false,
    riskTier: "low",
    memoryEnabled: false,
    answerLength: "balanced",
    refusedTopics: "",
    routeExamples: [],
    routable: true,
  };
}

export function asRiskTier(value: string): RiskTier {
  return value === "medium" || value === "high" ? value : "low";
}

export function asAnswerLength(value: string): AnswerLength {
  return value === "short" || value === "thorough" ? value : "balanced";
}

export function draftFromAgent(agent: AgentDto): AgentDraft {
  return {
    name: agent.name,
    description: agent.description,
    intendedPurpose: agent.intendedPurpose,
    modelId: normalizeModelId(agent.modelId),
    systemPrompt: agent.systemPrompt,
    openingQuestions: [...agent.openingQuestions],
    kbIds: [...agent.kbIds],
    toolIds: [...agent.toolIds],
    pipelineIds: [...(agent.pipelineIds ?? [])],
    citeSources: agent.citeSources,
    onlyFromSources: agent.onlyFromSources,
    riskTier: asRiskTier(agent.riskTier),
    memoryEnabled: agent.memoryEnabled,
    answerLength: asAnswerLength(agent.answerLength),
    refusedTopics: agent.refusedTopics,
    routeExamples: [...(agent.routeExamples ?? [])],
    routable: agent.routable ?? true,
  };
}

function fields(draft: AgentDraft) {
  return {
    description: draft.description.trim(),
    intendedPurpose: draft.intendedPurpose.trim(),
    modelId: draft.modelId,
    systemPrompt: draft.systemPrompt,
    openingQuestions: draft.openingQuestions.map((q) => q.trim()).filter(Boolean),
    kbIds: draft.kbIds,
    toolIds: draft.toolIds,
    pipelineIds: draft.pipelineIds,
    citeSources: draft.citeSources,
    onlyFromSources: draft.onlyFromSources,
    riskTier: draft.riskTier,
    memoryEnabled: draft.memoryEnabled,
    answerLength: draft.answerLength,
    refusedTopics: draft.refusedTopics,
    routeExamples: draft.routeExamples
      .map((e) => e.trim())
      .filter(Boolean)
      .slice(0, MAX_ROUTE_EXAMPLES),
    routable: draft.routable,
  };
}

export function draftToCreate(draft: AgentDraft): CreateAgentRequest {
  return { name: draft.name.trim() || "Untitled agent", ...fields(draft), status: "draft" };
}

export interface SaveOptions {
  /** The `draftRevision` this edit started from; the server answers 409 if someone saved since. */
  expectedDraftRevision?: number | null | undefined;
  /** Short release note stored on the published version; ignored for draft saves. */
  changeSummary?: string | null | undefined;
  /** Admin override to publish even when eval cases have not passed for this draft revision. */
  skipEvalGate?: boolean | undefined;
}

// A draft save sends no `status`: the server keeps a published agent published and only moves
// its draft columns, so live users stay on the published version.
export function draftToUpdate(
  draft: AgentDraft,
  publish: boolean,
  options: SaveOptions = {},
): UpdateAgentRequest {
  const summary = options.changeSummary?.trim();
  return {
    name: draft.name.trim() || "Untitled agent",
    ...fields(draft),
    ...(publish ? { status: "published", publish: true } : { publish: false }),
    ...(publish && options.skipEvalGate ? { skipEvalGate: true } : {}),
    ...(typeof options.expectedDraftRevision === "number"
      ? { expectedDraftRevision: options.expectedDraftRevision }
      : {}),
    ...(publish && summary ? { changeSummary: summary } : {}),
  };
}

export type PublishState =
  | { kind: "draft" }
  | { kind: "published"; version: number; pendingEdits: boolean };

/** Topbar status: never-published drafts vs the live version, plus whether edits await publish. */
export function publishState(agent: AgentDto, dirty: boolean): PublishState {
  if (!agent.publishedVersionId && agent.status === "draft") return { kind: "draft" };
  return {
    kind: "published",
    version: agent.version,
    pendingEdits: dirty || agent.hasUnpublishedChanges === true,
  };
}

export function isDirty(draft: AgentDraft, agent: AgentDto): boolean {
  return JSON.stringify(draft) !== JSON.stringify(draftFromAgent(agent));
}

export function toggleId(ids: readonly string[], id: string): string[] {
  return ids.includes(id) ? ids.filter((x) => x !== id) : [...ids, id];
}

/** Adds or removes a whole group, leaving every other id where it was. */
export function setIds(ids: readonly string[], group: readonly string[], on: boolean): string[] {
  return on
    ? [...ids, ...group.filter((id) => !ids.includes(id))]
    : ids.filter((id) => !group.includes(id));
}

export function insertVariable(prompt: string, variable: string): string {
  if (!prompt) return variable;
  return /\s$/.test(prompt) ? `${prompt}${variable}` : `${prompt} ${variable}`;
}

// ---- List ----

export type AgentFilter = "all" | "published" | "drafts";

export function filterAgents(
  agents: readonly AgentDto[],
  filter: AgentFilter,
  query: string,
): AgentDto[] {
  const q = query.trim().toLowerCase();
  return agents.filter((a) => {
    if (filter === "published" && a.status !== "published") return false;
    if (filter === "drafts" && a.status !== "draft") return false;
    if (!q) return true;
    return `${a.name} ${a.description}`.toLowerCase().includes(q);
  });
}

/** Quiet card metadata; counts only when they say something. */
export function agentMeta(agent: AgentDto): string[] {
  const kb = agent.kbIds.length;
  const tools = agent.toolIds.length;
  return [
    normalizeModelId(agent.modelId),
    `v${agent.version}`,
    `${kb} ${kb === 1 ? "KB" : "KBs"}`,
    `${tools} ${tools === 1 ? "tool" : "tools"}`,
  ];
}

// ---- Starter templates ----

export interface StarterTemplate {
  id: string;
  label: string;
  hint: string;
  draft: Partial<AgentDraft>;
}

export const STARTER_TEMPLATES: readonly StarterTemplate[] = [
  {
    id: "support-triage",
    label: "Support Triage",
    hint: "Sorts tickets, drafts replies",
    draft: {
      name: "Support Triage",
      description: "Sorts incoming tickets by urgency and drafts a first reply.",
      intendedPurpose: "Customer support",
      systemPrompt:
        "You triage support tickets for {{project}}. Classify urgency (low, medium, high), name the product area, and draft a short, friendly first reply.",
      openingQuestions: ["Triage this ticket", "Draft a reply to this customer"],
      answerLength: "short",
    },
  },
  {
    id: "policy-qa",
    label: "Policy & Contract Q&A",
    hint: "Answers from your documents",
    draft: {
      name: "Policy & Contract Q&A",
      description: "Answers questions from company policies and contracts, with sources.",
      intendedPurpose: "Internal docs Q&A",
      systemPrompt:
        "Answer questions using only the attached policies and contracts. Quote the passage you rely on. If the sources do not cover it, say so.",
      openingQuestions: ["What does our leave policy say?", "Summarize the payment terms"],
      citeSources: true,
      onlyFromSources: true,
      riskTier: "medium",
    },
  },
  {
    id: "release-notes",
    label: "Release Notes Writer",
    hint: "Turns changes into notes",
    draft: {
      name: "Release Notes Writer",
      description: "Turns merged changes into clear, customer-facing release notes.",
      intendedPurpose: "Writing",
      systemPrompt:
        "Turn the changes the user pastes into release notes grouped as New, Improved and Fixed. Plain words, no internal ticket numbers.",
      openingQuestions: ["Write notes for these changes"],
      answerLength: "balanced",
    },
  },
];

export function draftFromTemplate(template: StarterTemplate | null): AgentDraft {
  return { ...emptyDraft(), ...(template ? template.draft : {}) };
}

// ---- Builder chat (Create agent) ----

export interface BuilderStep {
  id: "purpose" | "length" | "sources";
  question: string;
  chips: readonly string[];
}

export const BUILDER_STEPS: readonly BuilderStep[] = [
  {
    id: "purpose",
    question: "What should this agent do?",
    chips: ["Customer support", "Internal docs Q&A", "Code reviewer", "Writing"],
  },
  {
    id: "length",
    question: "How long should answers be?",
    chips: ["Short", "Balanced", "Thorough"],
  },
  {
    id: "sources",
    question: "Should it cite sources?",
    chips: ["Cite sources", "Only from sources", "No sources"],
  },
];

const PURPOSES: Record<string, Partial<AgentDraft>> = {
  "Customer support": {
    name: "Support assistant",
    description: "Answers customer questions politely and escalates when unsure.",
    systemPrompt:
      "You help customers of {{project}}. Be warm and brief. If you are not sure, say so and offer to escalate.",
    openingQuestions: ["How do I reset my password?", "Where is my order?"],
  },
  "Internal docs Q&A": {
    name: "Docs Q&A",
    description: "Answers questions from internal documents.",
    systemPrompt: "Answer from the attached documents. Quote what you rely on.",
    openingQuestions: ["What does the handbook say about travel?"],
    citeSources: true,
  },
  "Code reviewer": {
    name: "Code reviewer",
    description: "Reviews code for bugs, clarity and risky changes.",
    systemPrompt:
      "Review the code the user shares. List real bugs first, then clarity issues. Suggest the smallest fix.",
    openingQuestions: ["Review this diff"],
    riskTier: "medium",
  },
  Writing: {
    name: "Writing assistant",
    description: "Drafts and edits clear, plain-language text.",
    systemPrompt: "Help the user write clearly. Keep their voice; cut filler.",
    openingQuestions: ["Tighten this paragraph"],
  },
};

/** One-tap or typed answer to a builder question, folded into the draft. */
export function applyBuilderAnswer(
  draft: AgentDraft,
  step: BuilderStep["id"],
  answer: string,
): AgentDraft {
  const text = answer.trim();
  if (!text) return draft;
  switch (step) {
    case "purpose": {
      const preset = PURPOSES[text];
      if (preset) return { ...draft, ...preset, intendedPurpose: text };
      const name = text.length > 40 ? `${text.slice(0, 40).trim()}…` : text;
      return {
        ...draft,
        intendedPurpose: text,
        name: draft.name || name,
        description: draft.description || text,
        systemPrompt: draft.systemPrompt || `You help with: ${text}.`,
      };
    }
    case "length":
      return { ...draft, answerLength: asAnswerLength(text.toLowerCase()) };
    case "sources": {
      const t = text.toLowerCase();
      if (t.startsWith("only")) return { ...draft, citeSources: true, onlyFromSources: true };
      if (t.startsWith("no")) return { ...draft, citeSources: false, onlyFromSources: false };
      return { ...draft, citeSources: true };
    }
  }
}

/** `toolIds` without the tools of one server, given as the server or as its profile here. */
export function withoutServerTools(
  toolIds: readonly string[],
  server: Pick<McpServerDto, "tools">,
): string[] {
  const gone = new Set(server.tools.map((tool) => tool.id));
  return toolIds.filter((id) => !gone.has(id));
}
