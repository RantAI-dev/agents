import type { AgentDto } from "@rantai/api-client";
import { useState } from "react";
import { DEFAULT_MODEL_ID, normalizeModelId } from "./data";

/**
 * The chat's agent and model. Picking an agent switches the model to that agent's own, so a
 * chat with an agent runs on the model its builder chose; the user can still change it after.
 */
export function useAgentModel(agents: readonly AgentDto[]) {
  const [model, setModel] = useState(DEFAULT_MODEL_ID);
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);
  /** The person picked a model themselves (an agent's own model doesn't count). */
  const [modelChosen, setModelChosen] = useState(false);

  const chooseModel = (id: string) => {
    setModel(id);
    setModelChosen(true);
  };

  const chooseAgent = (agent: AgentDto) => {
    setSelectedAgentId(agent.id);
    setModel(normalizeModelId(agent.modelId));
    setModelChosen(false);
  };

  const selectAgent = (id: string | null) => {
    const agent = id ? agents.find((a) => a.id === id) : undefined;
    if (agent) chooseAgent(agent);
    else setSelectedAgentId(id);
  };

  return {
    model,
    setModel,
    modelChosen,
    chooseModel,
    selectedAgentId,
    setSelectedAgentId,
    selectAgent,
    chooseAgent,
  };
}
