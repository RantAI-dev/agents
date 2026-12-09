import type { AgentDto, RantaiApi } from "@rantai/api-client";
import { type ReactNode, useState } from "react";
import { useResource } from "../../lib/resource";
import { AgentEditorView } from "./AgentEditorView";
import { AgentsList } from "./AgentsList";
import { CreateAgentView } from "./CreateAgentView";
import { type AgentDraft, type StarterTemplate, draftFromTemplate } from "./agentDraft";
import { createAgentFromDraft, loadAgents } from "./agentsApi";

export type AgentsScreen =
  | { kind: "list" }
  | { kind: "create"; draft: AgentDraft }
  | { kind: "edit"; agent: AgentDto };

export interface AgentsViewProps {
  api: RantaiApi;
  onStartChatWithAgent: (agent: AgentDto) => void;
  /** Notifies the shell so the composer picks up edits to default or custom agents immediately. */
  onAgentsChanged?: () => void;
  /** Starting sub-view (tests, deep links); the list by default. */
  initialScreen?: AgentsScreen;
  /** `embedded` drops the list's own title so a host page (Admin) can own the header. */
  chrome?: "standalone" | "embedded";
  /** Host header for the list screen when embedded; receives the "new agent" action. */
  renderHead?: (create: () => void) => ReactNode;
}

export function AgentsView({
  api,
  onStartChatWithAgent,
  onAgentsChanged,
  initialScreen = { kind: "list" },
  chrome = "standalone",
  renderHead,
}: AgentsViewProps) {
  const [screen, setScreen] = useState<AgentsScreen>(initialScreen);
  const [agents, reload] = useResource(loadAgents, api);

  const openCreate = (template: StarterTemplate | null) =>
    setScreen({ kind: "create", draft: draftFromTemplate(template) });

  const create = async (draft: AgentDraft, publish: boolean) => {
    const agent = await createAgentFromDraft(api, draft, publish);
    reload();
    onAgentsChanged?.();
    setScreen({ kind: "edit", agent });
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
    return (
      <CreateAgentView api={api} initialDraft={screen.draft} onBack={toList} onCreate={create} />
    );
  }
  if (screen.kind === "edit") {
    return (
      <AgentEditorView
        key={screen.agent.id}
        api={api}
        agent={screen.agent}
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
      head={renderHead?.(() => openCreate(null))}
      agents={agents}
      onRetry={reload}
      onCreate={openCreate}
      onChat={onStartChatWithAgent}
      onEdit={(agent) => setScreen({ kind: "edit", agent })}
      onDelete={remove}
    />
  );
}
