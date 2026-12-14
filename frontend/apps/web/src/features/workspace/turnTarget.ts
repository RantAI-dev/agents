// Which agent, mode, routing and model one turn is sent with. Pure, so the composer's three
// entry points (main chat, project chat, quick start) cannot drift apart.
import type { AgentDto } from "@rantai/api-client";
import { DEFAULT_KNOWLEDGE_CHAT_PURPOSE } from "../agents/agentDraft";
import type { ChatMode } from "./data";

export interface TurnTarget {
  agentId: string | null;
  mode: "just-chat" | "knowledge-chat" | null;
  /** `auto` asks the server to pick the agent for each turn. */
  routing: "auto" | null;
  /** `null` lets the answering agent use its own model. */
  model: string | null;
}

export function turnTarget(opts: {
  selectedAgentId: string | null;
  chatMode: ChatMode;
  defaultJustChatId: string | null;
  defaultKnowledgeId: string | null;
  model: string;
  /** The person picked a model themselves; otherwise the answering agent keeps its own. */
  modelChosen: boolean;
}): TurnTarget {
  const { selectedAgentId, chatMode } = opts;
  const model = opts.modelChosen ? opts.model : null;
  if (!selectedAgentId && chatMode === "auto") {
    return { agentId: null, mode: null, routing: "auto", model };
  }
  const agentId =
    selectedAgentId ??
    (chatMode === "knowledge-chat" ? opts.defaultKnowledgeId : opts.defaultJustChatId) ??
    null;
  const mode = agentId || chatMode === "auto" ? null : chatMode;
  return { agentId, mode, routing: null, model };
}

/** The agent answers from documents: the built-in Knowledge Chat, or one with its own sources. */
export function readsKnowledge(agent: Pick<AgentDto, "intendedPurpose" | "kbIds">): boolean {
  return agent.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE || agent.kbIds.length > 0;
}
