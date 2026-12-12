import type { AgentDto, ChatSessionDto } from "@rantai/api-client";
import { useState } from "react";
import { DEFAULT_JUST_CHAT_PURPOSE, DEFAULT_KNOWLEDGE_CHAT_PURPOSE } from "../agents/agentDraft";
import type { OffAgents } from "../agents/useOffAgents";
import { type ChatMode, DEFAULT_MODEL_ID, normalizeModelId } from "./data";

/** The model a chat with this agent runs on: the published one, never an unpublished draft's. */
export function agentModel(agent: AgentDto | null): string {
  return agent ? normalizeModelId(agent.publishedModelId ?? agent.modelId) : DEFAULT_MODEL_ID;
}

/** The mode a saved chat goes on in; one fixed without an agent of its own is on Just Chat. */
export function savedChatMode(session: Pick<ChatSessionDto, "routingMode">): ChatMode {
  return session.routingMode === "fixed" ? "just-chat" : "auto";
}

/**
 * The chat's agent and model. An agent answers on the model its builder published, unless the
 * person picks another one; picking an agent or opening a chat drops that pick.
 */
export function useAgentModel(agents: readonly AgentDto[], off: OffAgents | null) {
  const [chatMode, setChatMode] = useState<ChatMode>("auto");
  const [chosenModel, setChosenModel] = useState<string | null>(null);
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);

  const selectAgent = (id: string | null) => {
    setSelectedAgentId(id);
    // Auto and the plain modes keep the person's pick; a named agent brings its own model.
    if (id) setChosenModel(null);
  };

  const selectedAgent = agents.find((a) => a.id === selectedAgentId) ?? null;
  const withPurpose = (purpose: string) =>
    agents.find((a) => a.intendedPurpose === purpose) ?? null;
  const defaultJustChat = withPurpose(DEFAULT_JUST_CHAT_PURPOSE);
  const defaultKnowledge = withPurpose(DEFAULT_KNOWLEDGE_CHAT_PURPOSE);
  const activeAgent =
    selectedAgent ?? (chatMode === "knowledge-chat" ? defaultKnowledge : defaultJustChat);
  const isOff = (id: string) => off?.isOff(id) === true;

  return {
    chatMode,
    setChatMode,
    defaultJustChat,
    defaultKnowledge,
    /** Who answers next; in Auto this is Just Chat until the server has picked. */
    activeAgent,
    isOff,
    /** A new chat does not start on an agent the person turned off; a running one keeps it. */
    leaveOffAgent: () => {
      // The picked id itself, too: the agent may lie past the first page of `agents`.
      const ids = [selectedAgentId, activeAgent?.id];
      if (!ids.some((id) => id && isOff(id))) return;
      setSelectedAgentId(null);
      setChatMode("auto");
    },
    /** What the model menu shows for the agent that would answer (`null` in Auto). */
    model: chosenModel ?? agentModel(selectedAgent ?? (chatMode === "auto" ? null : activeAgent)),
    modelChosen: chosenModel !== null,
    chooseModel: (id: string) => setChosenModel(id),
    selectedAgentId,
    /** Opening a saved chat: its own agent or Auto, nothing the last chat was set to. */
    restoreAgent: (session: Pick<ChatSessionDto, "agentId" | "routingMode">) => {
      setSelectedAgentId(session.agentId ?? null);
      setChatMode(savedChatMode(session));
      setChosenModel(null);
    },
    selectAgent,
    chooseAgent: (agent: AgentDto) => selectAgent(agent.id),
  };
}
