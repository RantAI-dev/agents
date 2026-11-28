import type { AgentDto, KbDto, ProjectDto } from "@rantai/api-client";
import { useEffect, useReducer, useRef, useState } from "react";
import { type RantaiApi, editionOf, api as liveApi, useHealth } from "../../lib/api";
import { settle, useResource } from "../../lib/resource";
import { AgentsView } from "../agents/AgentsView";
import { KnowledgeView } from "../knowledge/KnowledgeView";
import { PrismsView } from "../prisms/PrismsView";
import { SearchView } from "../search/SearchView";
import { SettingsModal } from "../settings/SettingsModal";
import type { SettingsTabId } from "../settings/tabs";
import { ToolsView } from "../tools/ToolsView";
import { ChatThreadView } from "./ChatThreadView";
import { Composer } from "./Composer";
import { ProjectsView } from "./ProjectsView";
import { Sidebar } from "./Sidebar";
import { WorkspaceHeader } from "./WorkspaceHeader";
import {
  EMPTY_SIDEBAR,
  emptyThread,
  loadSidebar,
  runChatTurn,
  threadFromDetail,
  threadReducer,
  withCreatedChat,
} from "./chatThread";
import { PRIMARY_NAV, type RecentChat, SAMPLE_USER } from "./data";
import {
  INITIAL_WORKSPACE,
  type WorkspaceAction,
  type WorkspaceView,
  workspaceReducer,
} from "./incognito";
import { pathForChat, pathForView } from "./workspaceUrl";

/** Phones start with the sidebar folded so the composer is visible. */
function startsCollapsed(): boolean {
  return (
    typeof window !== "undefined" && (window.matchMedia?.("(max-width: 760px)").matches ?? false)
  );
}

interface Extras {
  agents: AgentDto[];
  credits: number | null;
}

const EMPTY_EXTRAS: Extras = { agents: [], credits: null };

async function loadExtras(api: RantaiApi): Promise<Extras> {
  const [agents, credits] = await Promise.all([
    settle(() => api.listAgents()),
    settle(() => api.getBillingCredits()),
  ]);
  return {
    agents: agents.kind === "ready" ? agents.data.data : [],
    credits: credits.kind === "ready" ? credits.data.totalRemaining : null,
  };
}

export interface WorkspaceShellProps {
  api?: RantaiApi;
  /** Route-driven active destination (e.g. `/agents`, `/tools`). */
  routeView?: WorkspaceView;
  /** Route-driven chat session ID (e.g. `/chat/:chatId`). */
  routeChatId?: string | null;
  /** Syncs workspace navigation into the URL router. */
  onNavigatePath?: (to: string, replace?: boolean) => void;
}

export function WorkspaceShell({
  api = liveApi,
  routeView,
  routeChatId = null,
  onNavigatePath,
}: WorkspaceShellProps) {
  const health = useHealth();
  const edition = editionOf(health);
  const [collapsed, setCollapsed] = useState(startsCollapsed);
  const [{ incognito, view }, dispatch] = useReducer(workspaceReducer, {
    ...INITIAL_WORKSPACE,
    view: routeView ?? INITIAL_WORKSPACE.view,
  });
  const [thread, threadDispatch] = useReducer(threadReducer, emptyThread());
  const [sidebar] = useResource(() => loadSidebar(api), api);
  const [extras] = useResource(() => loadExtras(api), api);
  const [projectsOverride, setProjectsOverride] = useState<ProjectDto[] | null>(null);
  const [created, setCreated] = useState<RecentChat[]>([]);
  const streamRef = useRef<AbortController | null>(null);
  const [model, setModel] = useState("just-chat");
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(null);
  const [selectedAgentId, setSelectedAgentId] = useState<string | null>(null);
  const [activeKbs, setActiveKbs] = useState<KbDto[]>([]);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTabId>("account");
  const user = SAMPLE_USER;
  const activeView = routeView ?? view;
  const activeItem = PRIMARY_NAV.find((n) => n.id === activeView);
  const live = sidebar.kind === "ready" ? sidebar.data : EMPTY_SIDEBAR;
  const liveExtras = extras.kind === "ready" ? extras.data : EMPTY_EXTRAS;
  const projects = projectsOverride ?? live.projects;
  const recents = [...created, ...live.recents.filter((r) => !created.some((c) => c.id === r.id))];

  // Sync browser Back/Forward and direct URL loads (`/agents`, `/tools`, `/chat/:id`).
  useEffect(() => {
    if (!routeView) return;
    if (routeView !== view) {
      streamRef.current?.abort();
      streamRef.current = null;
      dispatch({ type: "navigate", view: routeView });
    }
  }, [routeView, view]);

  useEffect(() => {
    if (activeView !== "chat") return;
    if (!routeChatId) {
      if (thread.chatId && !thread.incognito && !thread.streaming) {
        threadDispatch({ type: "reset", incognito: false });
      }
      return;
    }
    if (thread.chatId === routeChatId) return;
    let cancelled = false;
    void api.getChat(routeChatId).then(
      (detail) => {
        if (cancelled) return;
        setSelectedProjectId(detail.session.projectId ?? null);
        setSelectedAgentId(detail.session.agentId ?? null);
        threadDispatch({ type: "load", thread: threadFromDetail(detail) });
      },
      () => undefined,
    );
    return () => {
      cancelled = true;
    };
  }, [activeView, api, routeChatId, thread.chatId, thread.incognito, thread.streaming]);

  /** Every workspace transition starts a fresh chat; any in-flight stream is dropped. */
  const go = (action: WorkspaceAction) => {
    streamRef.current?.abort();
    streamRef.current = null;
    const next = workspaceReducer({ incognito, view: activeView }, action);
    if (next.incognito) {
      setSelectedProjectId(null);
      setActiveKbs([]);
    }
    threadDispatch({ type: "reset", incognito: next.incognito });
    dispatch(action);
    onNavigatePath?.(pathForView(next.view));
  };

  const send = (text: string) => {
    if (thread.streaming) return;
    const controller = new AbortController();
    streamRef.current = controller;
    const input = {
      chatId: thread.chatId,
      incognito,
      text,
      model,
      projectId: incognito ? null : selectedProjectId,
      agentId: selectedAgentId,
      kbIds: incognito ? [] : activeKbs.map((kb) => kb.id),
    };
    void runChatTurn(api, input, threadDispatch, controller.signal).then((chat) => {
      if (chat) {
        setCreated((list) => withCreatedChat(list, chat));
        if (!chat.isIncognito) onNavigatePath?.(pathForChat(chat.id), true);
      }
    });
  };

  const openRecent = (id: string) => {
    streamRef.current?.abort();
    streamRef.current = null;
    dispatch({ type: "new-chat" });
    onNavigatePath?.(pathForChat(id));
    void api.getChat(id).then(
      (detail) => {
        setSelectedProjectId(detail.session.projectId ?? null);
        setSelectedAgentId(detail.session.agentId ?? null);
        threadDispatch({ type: "load", thread: threadFromDetail(detail) });
      },
      () => undefined,
    );
  };

  const startChatWithAgent = (agent: AgentDto) => {
    go({ type: "new-chat" });
    setSelectedAgentId(agent.id);
    if (agent.modelId) setModel(agent.modelId);
  };

  const startChatInProject = (project: ProjectDto) => {
    go({ type: "new-chat" });
    setSelectedProjectId(project.id);
  };

  const askKnowledge = (kb: KbDto) => {
    go({ type: "new-chat" });
    setActiveKbs((prev) => (prev.some((x) => x.id === kb.id) ? prev : [...prev, kb]));
  };

  const openBilling = () => {
    setSettingsTab("billing");
    setSettingsOpen(true);
  };

  const hasThread = thread.messages.length > 0;
  const composer = (
    <Composer
      incognito={incognito}
      firstName={user.name}
      model={model}
      onModelChange={setModel}
      onSend={send}
      docked={hasThread}
      busy={thread.streaming}
      agents={liveExtras.agents}
      selectedAgentId={selectedAgentId}
      onSelectAgent={setSelectedAgentId}
      projects={projects}
      selectedProjectId={selectedProjectId}
      onSelectProject={setSelectedProjectId}
      activeKbs={activeKbs}
      onRemoveKb={(id) => setActiveKbs((list) => list.filter((kb) => kb.id !== id))}
    />
  );

  const renderMain = () => {
    switch (activeView) {
      case "search":
        return (
          <SearchView
            api={api}
            recents={recents}
            projects={projects}
            onOpenChat={openRecent}
            onNavigate={(dest) => go({ type: "navigate", view: dest })}
          />
        );
      case "projects":
        return (
          <ProjectsView
            projects={projects}
            api={api}
            onProjectsChange={setProjectsOverride}
            onStartChatInProject={startChatInProject}
          />
        );
      case "agents":
        return <AgentsView api={api} onStartChatWithAgent={startChatWithAgent} />;
      case "prisms":
        return <PrismsView api={api} />;
      case "tools":
        return <ToolsView api={api} />;
      case "knowledge":
        return <KnowledgeView api={api} onAskKnowledge={askKnowledge} />;
      case "chat":
        return hasThread ? (
          <div className="convo">
            <ChatThreadView thread={thread} />
            {composer}
          </div>
        ) : (
          composer
        );
    }
  };

  return (
    <div className="shell">
      <Sidebar
        user={user}
        recents={recents}
        collapsed={collapsed}
        onToggleCollapsed={() => setCollapsed((v) => !v)}
        activeNav={activeItem?.id ?? null}
        onNavigate={(id) => go({ type: "navigate", view: id })}
        onNewChat={() => go({ type: "new-chat" })}
        onOpenSettings={() => setSettingsOpen(true)}
        onOpenBilling={openBilling}
        creditsRemaining={edition === "cloud" ? liveExtras.credits : null}
        onOpenRecent={openRecent}
        activeChatId={thread.incognito ? null : thread.chatId}
        onSignOut={() => void api.logout().catch(() => undefined)}
      />
      <main className="main">
        <WorkspaceHeader
          incognito={incognito}
          onToggleIncognito={() => go({ type: "toggle-incognito" })}
          health={health}
          firstName={user.name}
        />
        {renderMain()}
      </main>
      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        tab={settingsTab}
        onTabChange={setSettingsTab}
        user={user}
        edition={edition}
        api={api}
      />
    </div>
  );
}
