import type { AgentDto, RantaiApi } from "@rantai/api-client";
import { type ReactNode, useEffect, useState } from "react";
import { useResource } from "../../lib/resource";
import { AgentEditorView } from "./AgentEditorView";
import { type AgentOpening, AgentStart } from "./AgentStart";
import { AgentsList } from "./AgentsList";
import type { AgentDraft } from "./agentDraft";
import { createAgentFromDraft, loadAgents } from "./agentsApi";
import type { OffAgents } from "./useOffAgents";

export type AgentsScreen =
  | { kind: "list" }
  | { kind: "create" }
  | { kind: "edit"; agent: AgentDto; opening?: AgentOpening };

export interface AgentsViewProps {
  api: RantaiApi;
  onStartChatWithAgent: (agent: AgentDto) => void;
  /** Notifies the shell so the composer picks up edits to default or custom agents immediately. */
  onAgentsChanged?: () => void;
  off?: OffAgents | null | undefined;
  /** Starting sub-view (tests, deep links); the list by default. */
  initialScreen?: AgentsScreen;
  /** `embedded` drops the list's own title so a host page (Admin) can own the header. */
  chrome?: "standalone" | "embedded";
  /** Host header for the list screen when embedded; receives the "new agent" action. */
  renderHead?: (create: () => void) => ReactNode;
  /** Opens this agent's editor once the list has loaded (a deep link); ignored if not found. */
  openAgentId?: string | undefined;
}

export function AgentsView({
  api,
  onStartChatWithAgent,
  onAgentsChanged,
  off,
  initialScreen = { kind: "list" },
  chrome = "standalone",
  renderHead,
  openAgentId,
}: AgentsViewProps) {
  const [screen, setScreen] = useState<AgentsScreen>(initialScreen);
  const [agents, reload] = useResource(loadAgents, api);
  const [opened, setOpened] = useState<string | null>(null);

  useEffect(() => {
    if (!openAgentId || opened === openAgentId || agents.kind !== "ready") return;
    setOpened(openAgentId);
    const agent = agents.data.find((a) => a.id === openAgentId);
    if (agent) setScreen({ kind: "edit", agent });
  }, [openAgentId, opened, agents]);

  const openCreate = () => setScreen({ kind: "create" });

  const create = async (draft: AgentDraft, opening: AgentOpening) => {
    const started = screen;
    const agent = await createAgentFromDraft(api, draft);
    reload();
    onAgentsChanged?.();
    // Someone who left while it was saving stays where they went, even on another new agent.
    setScreen((now) => (now === started ? { kind: "edit", agent, opening } : now));
  };

  const remove = async (agent: AgentDto) => {
    await api.deleteAgent(agent.id);
    reload();
    onAgentsChanged?.();
    setScreen({ kind: "list" });
  };

  const toList = () => {
    reload();
    setScreen({ kind: "list" });
  };

  if (screen.kind === "create") {
    return <AgentStart api={api} onBack={toList} onCreate={create} />;
  }
  if (screen.kind === "edit") {
    return (
      <AgentEditorView
        key={screen.agent.id}
        api={api}
        agent={screen.agent}
        initialLog={screen.opening?.log}
        {...(screen.opening?.section ? { initialSection: screen.opening.section } : {})}
        onBack={toList}
        onSaved={() => {
          reload();
          onAgentsChanged?.();
        }}
        onDelete={remove}
      />
    );
  }
  return (
    <AgentsList
      chrome={chrome}
      off={off}
      head={renderHead?.(openCreate)}
      agents={agents}
      onRetry={reload}
      onCreate={openCreate}
      onChat={onStartChatWithAgent}
      onEdit={(agent) => setScreen({ kind: "edit", agent })}
    />
  );
}
