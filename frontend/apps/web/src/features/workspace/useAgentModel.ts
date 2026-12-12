import type { AgentDto } from "@rantai/api-client";
import { useState } from "react";
import { DEFAULT_MODEL_ID, normalizeModelId } from "./data";

/** The model a chat with this agent runs on: the published one, never an unpublished draft's. */
export function agentModel(agent: AgentDto | null): string {
  return agent ? normalizeModelId(agent.publishedModelId ?? agent.modelId) : DEFAULT_MODEL_ID;
}

/**
 * The chat's agent and model. An agent answers on the model its builder published, unless the
 * person picks another one; picking an agent or opening a chat drops that pick.
 */
export function useAgentModel(agents: readonly AgentDto[]) {
  const [chosenModel, setChosenModel] = useState<string | null>(null);
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);

  const selectAgent = (id: string | null) => {
    setSelectedAgentId(id);
    // Auto and the plain modes keep the person's pick; a named agent brings its own model.
    if (id) setChosenModel(null);
  };

  return {
    /** What the model menu shows for the agent that would answer (`null` in Auto). */
    modelFor: (agent: AgentDto | null) => chosenModel ?? agentModel(agent),
    modelChosen: chosenModel !== null,
    chooseModel: (id: string) => setChosenModel(id),
    selectedAgentId,
    selectedAgent: agents.find((a) => a.id === selectedAgentId) ?? null,
    /** Opening a saved chat: its own agent, and none of the last chat's model pick. */
    restoreAgent: (id: string | null) => {
      setSelectedAgentId(id);
      setChosenModel(null);
    },
    selectAgent,
    chooseAgent: (agent: AgentDto) => selectAgent(agent.id),
  };
}
