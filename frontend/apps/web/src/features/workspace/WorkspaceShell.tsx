import type { AgentDto, ChatAttachmentDto, KbDto, ProjectDto } from "@rantai/api-client";
import { useEffect, useReducer, useRef, useState } from "react";
import { type RantaiApi, editionOf, api as liveApi, useHealth } from "../../lib/api";
import { useResource } from "../../lib/resource";
import { AgentsView } from "../agents/AgentsView";
import { DEFAULT_JUST_CHAT_PURPOSE, DEFAULT_KNOWLEDGE_CHAT_PURPOSE } from "../agents/agentDraft";
import { agentGlyph } from "../agents/aiDraft";
import { KnowledgeView } from "../knowledge/KnowledgeView";
import { PrismCanvasPane } from "../prisms/PrismCanvasPane";
import { PrismsView } from "../prisms/PrismsView";
import { type FixRequest, fixPrompt } from "../prisms/prismRuntime";
import { ProjectWorkspace } from "../projects/ProjectWorkspace";
import { SearchView } from "../search/SearchView";
import { SettingsModal } from "../settings/SettingsModal";
import { applyChatWidth, readPreferences } from "../settings/preferences";
import type { SettingsTabId } from "../settings/tabs";
import { ToolsView } from "../tools/ToolsView";
import { approveToolRequest, denyToolRequest } from "../tools/tools";
import { ChatThreadView } from "./ChatThreadView";
import { Composer, type SendExtras } from "./Composer";
import { ProjectsView, removeProject, upsertProject } from "./ProjectsView";
import { Sidebar } from "./Sidebar";
import { useAgentSwitch } from "./SwitchAgent";
import { ViewStage } from "./ViewStage";
import { WorkspaceHeader } from "./WorkspaceHeader";
import { useChatContext } from "./chatContext";
import {
  EMPTY_SIDEBAR,
  emptyThread,
  loadSidebar,
  threadFromDetail,
  threadReducer,
  withCreatedChat,
} from "./chatThread";
import { LEFT_CHAT, SIGNED_OUT, type TurnInput, rejoinChatRun, runChatTurn } from "./chatTurn";
import { useCurrentUser } from "./currentUser";
import { type ChatMode, PRIMARY_NAV, type RecentChat } from "./data";
import {
  INITIAL_WORKSPACE,
  type WorkspaceAction,
  type WorkspaceView,
  offersIncognito,
  workspaceReducer,
} from "./incognito";
import { type PrismBlock, createPrismFromBlock } from "./openInPrism";
import { useRecentEdits } from "./recentEdits";
import { turnTarget } from "./turnTarget";
import { useAgentModel } from "./useAgentModel";
import { useChatArtifacts } from "./useChatArtifacts";
import { ChatOpening, pendingChatId, useRouteChat } from "./useRouteChat";
import {
  AdminManagedNotice,
  EMPTY_EXTRAS,
  hiddenNavIdsFor,
  isWorkspaceViewBlocked,
  loadWorkspaceExtras,
} from "./workspaceFeatures";
import { pathForChat, pathForProject, pathForView } from "./workspaceUrl";

/** Phones start with the sidebar folded so the composer is visible. */
function startsCollapsed(): boolean {
  return (
    typeof window !== "undefined" && (window.matchMedia?.("(max-width: 760px)").matches ?? false)
  );
}

export interface WorkspaceShellProps {
  api?: RantaiApi;
  /** Route-driven active destination (e.g. `/agents`, `/tools`). */
  routeView?: WorkspaceView;
  /** Route-driven chat session ID (e.g. `/chat/:chatId`). */
  routeChatId?: string | null;
  /** Route-driven project ID (e.g. `/projects/:projectId`). */
  routeProjectId?: string | null;
  /** Syncs workspace navigation into the URL router. */
  onNavigatePath?: (to: string, replace?: boolean) => void;
}

export function WorkspaceShell({
  api = liveApi,
  routeView,
  routeChatId = null,
  routeProjectId = null,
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
  const artifacts = useChatArtifacts(api, thread);
  const [sidebar] = useResource(() => loadSidebar(api), api);
  const [extras, reloadExtras] = useResource(() => loadWorkspaceExtras(api), api);
  const [projectsOverride, setProjectsOverride] = useState<ProjectDto[] | null>(null);
  const [created, setCreated] = useState<RecentChat[]>([]);
  const streamRef = useRef<AbortController | null>(null);
  const [chatMode, setChatMode] = useState<ChatMode>("auto");
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(null);
  const [activeKbs, setActiveKbs] = useState<KbDto[]>([]);
  const chatCtx = useChatContext();
  const [openPrismId, setOpenPrismId] = useState<string | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTabId>("account");
  const [settingsMemoryOpen, setSettingsMemoryOpen] = useState(false);
  const recentEdits = useRecentEdits(api);
  const user = useCurrentUser(api, () => onNavigatePath?.("/login", true));
  const activeView = routeView ?? view;
  const activeItem = PRIMARY_NAV.find((n) => n.id === activeView);
  const live = sidebar.kind === "ready" ? sidebar.data : EMPTY_SIDEBAR;
  const liveExtras = extras.kind === "ready" ? extras.data : EMPTY_EXTRAS;
  const {
    modelFor,
    modelChosen,
    chooseModel,
    selectedAgentId,
    selectedAgent,
    restoreAgent,
    selectAgent,
    chooseAgent,
  } = useAgentModel(liveExtras.agents);
  const defaultJustChat =
    liveExtras.agents.find((a) => a.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE) ?? null;
  const defaultKnowledge =
    liveExtras.agents.find((a) => a.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE) ?? null;
  const modeAgent = chatMode === "knowledge-chat" ? defaultKnowledge : defaultJustChat;
  const model = modelFor(selectedAgent ?? (chatMode === "auto" ? null : modeAgent));
  const projects = projectsOverride ?? live.projects;
  const recents = recentEdits.apply([
    ...created,
    ...live.recents.filter((r) => !created.some((c) => c.id === r.id)),
  ]);

  /** Stops watching the answer on screen; unlike Stop, it goes on and is there on the way back. */
  const leaveStream = (reason = LEFT_CHAT) => {
    streamRef.current?.abort(reason);
    streamRef.current = null;
  };

  // Sync browser Back/Forward and direct URL loads (`/agents`, `/tools`, `/chat/:id`).
  useEffect(() => {
    if (!routeView) return;
    if (routeView !== view) {
      // Back and Forward keep the thread, so an answer on its way keeps streaming into it.
      dispatch({ type: "navigate", view: routeView });
    }
  }, [routeView, view]);

  useEffect(() => {
    if (activeView !== "chat" || routeChatId) return;
    if (thread.chatId && !thread.incognito && !thread.streaming) {
      threadDispatch({ type: "reset", incognito: false });
    }
  }, [activeView, routeChatId, thread.chatId, thread.incognito, thread.streaming]);

  const pendingChat = pendingChatId({
    onChatView: activeView === "chat",
    routeChatId,
    threadChatId: thread.chatId,
  });
  const opening = useRouteChat(api, pendingChat, (detail) => {
    leaveStream();
    // Back can land on a saved chat while Incognito is still on.
    if (incognito) dispatch({ type: "new-chat" });
    setSelectedProjectId(detail.session.projectId ?? null);
    restoreAgent(detail.session.agentId ?? null);
    threadDispatch({ type: "load", thread: threadFromDetail(detail) });
    if (detail.activeRunId) {
      const controller = new AbortController();
      streamRef.current = controller;
      const run = { chatId: detail.session.id, runId: detail.activeRunId };
      void rejoinChatRun(api, run, threadDispatch, controller.signal);
    }
  });

  /** Every workspace transition starts a fresh chat; any in-flight stream is dropped. */
  const go = (action: WorkspaceAction) => {
    leaveStream();
    const next = workspaceReducer({ incognito, view: activeView }, action);
    if (next.incognito || action.type === "new-chat") {
      setSelectedProjectId(null);
    }
    if (next.incognito) {
      setActiveKbs([]);
    }
    threadDispatch({ type: "reset", incognito: next.incognito });
    chatCtx.reset();
    setOpenPrismId(null);
    dispatch(action);
    onNavigatePath?.(pathForView(next.view));
  };

  /** Agent, mode, routing and model for the next turn, shared by every way a turn starts. */
  const targetFields = () => {
    const t = turnTarget({
      selectedAgentId,
      chatMode,
      defaultJustChatId: defaultJustChat?.id ?? null,
      defaultKnowledgeId: defaultKnowledge?.id ?? null,
      model,
      modelChosen,
    });
    return { model: t.model ?? "auto", mode: t.mode, routing: t.routing, agentId: t.agentId };
  };

  /** The URL follows the chat as soon as it exists, so a Stop can't strand a URL-less thread. */
  const startTurn = (input: TurnInput, signal: AbortSignal) =>
    void runChatTurn(api, input, threadDispatch, signal, (chat, left) => {
      setCreated((list) => withCreatedChat(list, chat));
      if (!chat.isIncognito && !left) onNavigatePath?.(pathForChat(chat.id), true);
    });

  const send = (text: string, extras: SendExtras = { prismIds: [] }) => {
    if (thread.streaming || pendingChat) return;
    const controller = new AbortController();
    streamRef.current = controller;
    const input = {
      chatId: thread.chatId,
      incognito,
      text,
      ...targetFields(),
      projectId: incognito ? null : selectedProjectId,
      kbIds: incognito ? [] : activeKbs.map((kb) => kb.id),
      prismIds: extras.prismIds,
      attachments: extras.attachments ?? [],
      toolIds: chatCtx.toolIds,
      designSystemId: chatCtx.designSystem?.id ?? null,
      useMemory: chatCtx.useMemory && !incognito,
    };
    startTurn(input, controller.signal);
  };

  const openRecent = (id: string) => {
    if (activeView === "chat" && thread.chatId === id) return;
    leaveStream();
    // A thread nobody watches would stay half-written; opening its chat again loads it afresh.
    if (thread.streaming) threadDispatch({ type: "reset", incognito: false });
    dispatch({ type: "new-chat" });
    onNavigatePath?.(pathForChat(id));
  };

  const startChatWithAgent = (agent: AgentDto) => {
    go({ type: "new-chat" });
    chooseAgent(agent);
  };

  const startChatInProject = (project: ProjectDto) => {
    go({ type: "new-chat" });
    setSelectedProjectId(project.id);
  };

  /** Starts a live chat directly from the inline composer inside `/projects/:id`. */
  const startChatInProjectWithPrompt = (project: ProjectDto, prompt: string) => {
    go({ type: "new-chat" });
    setSelectedProjectId(project.id);
    const controller = new AbortController();
    streamRef.current = controller;
    const input = {
      chatId: null,
      incognito: false,
      text: prompt,
      ...targetFields(),
      projectId: project.id,
      kbIds: [],
      prismIds: [],
      attachments: [],
      toolIds: chatCtx.toolIds,
      designSystemId: chatCtx.designSystem?.id ?? null,
      useMemory: chatCtx.useMemory,
    };
    startTurn(input, controller.signal);
  };

  const askKnowledge = (kb: KbDto) => {
    go({ type: "new-chat" });
    selectAgent(defaultKnowledge?.id ?? null);
    setChatMode("knowledge-chat");
    setActiveKbs((prev) => (prev.some((x) => x.id === kb.id) ? prev : [...prev, kb]));
  };

  /** Prompt-first creation from Prisms gallery/templates: starts a fresh chat and streams into the split canvas. */
  const startPrismBrief = ({
    prompt,
    designSystemId,
  }: {
    prompt: string;
    designSystemId: string | null;
  }) => {
    go({ type: "new-chat" });
    const controller = new AbortController();
    streamRef.current = controller;
    const input = {
      chatId: null,
      incognito: false,
      text: prompt,
      ...targetFields(),
      projectId: null,
      kbIds: [],
      prismIds: [],
      attachments: [],
      toolIds: chatCtx.toolIds,
      designSystemId,
      useMemory: chatCtx.useMemory,
    };
    startTurn(input, controller.signal);
  };

  const openSettingsAt = (tab: SettingsTabId, opts?: { memory?: boolean }) => {
    setSettingsTab(tab);
    setSettingsMemoryOpen(Boolean(opts?.memory));
    setSettingsOpen(true);
  };

  useEffect(() => {
    void api
      .getPersonalization()
      .then((p) => applyChatWidth(readPreferences(p.preferencesJson).chatWidth))
      .catch(() => undefined);
  }, [api]);

  const signOut = async () => {
    leaveStream(SIGNED_OUT);
    await api.logout().catch(() => undefined);
    onNavigatePath?.("/login", true);
  };

  const deleteChat = async (id: string) => {
    if (!(await recentEdits.remove(id))) return;
    setCreated((list) => list.filter((c) => c.id !== id));
    if (thread.chatId === id) go({ type: "new-chat" });
  };

  /** Retry re-sends the prompt and its files as a new turn; the earlier answer stays. */
  const retry = (prompt: string, attachments: readonly ChatAttachmentDto[] = []) =>
    send(prompt, { prismIds: [], attachments: [...attachments] });
  const agentSwitch = useAgentSwitch({
    api,
    thread,
    agents: liveExtras.agents,
    onPinned: chooseAgent,
    onRetry: retry,
  });

  /** Stop ends the answer on the server too and keeps what was written so far. */
  const stop = () => streamRef.current?.abort();

  const toggleKb = (kb: KbDto) =>
    setActiveKbs((list) =>
      list.some((x) => x.id === kb.id) ? list.filter((x) => x.id !== kb.id) : [...list, kb],
    );

  /** Saves the fenced block as a Prism and opens it beside the chat; the thread stays put. */
  const openInPrism = async (block: PrismBlock, title: string | null) => {
    try {
      const created = await createPrismFromBlock(api, block, title);
      artifacts.openPrism(created.id, created.latestVersion || 1);
    } catch {
      // The answer stays put; the Prisms gallery shows its own errors on the next visit.
    }
  };

  const openInStudio = (prismId: string) => {
    go({ type: "navigate", view: "prisms" });
    setOpenPrismId(prismId);
  };

  /** "Fix with AI": a targeted turn in this chat, with the Prism attached as context. */
  const fixWithAi = (req: FixRequest) =>
    send(fixPrompt(req, artifacts.slugFor(req.prismId)), { prismIds: [req.prismId] });

  const hasThread = thread.messages.length > 0;
  const activeAgent = selectedAgent ?? modeAgent;
  const activeProject = projects.find((p) => p.id === selectedProjectId) ?? null;
  const activeModeName =
    activeAgent?.name ?? (chatMode === "knowledge-chat" ? "Knowledge Chat" : "Just Chat");
  const knowledgeActive =
    activeKbs.length > 0 ||
    (activeAgent
      ? activeAgent.intendedPurpose === DEFAULT_KNOWLEDGE_CHAT_PURPOSE ||
        activeAgent.kbIds.length > 0
      : chatMode === "knowledge-chat");
  const chatTitle = recents.find((r) => r.id === thread.chatId)?.title ?? null;
  const composer = (
    <Composer
      incognito={incognito}
      firstName={user.name}
      chatMode={chatMode}
      onChatModeChange={setChatMode}
      model={model}
      onModelChange={chooseModel}
      onSend={send}
      onStop={stop}
      api={api}
      context={chatCtx}
      onToggleKb={toggleKb}
      docked={hasThread}
      busy={thread.streaming}
      stopping={thread.stopping}
      agents={liveExtras.agents}
      selectedAgentId={selectedAgentId}
      onSelectAgent={selectAgent}
      projects={projects}
      selectedProjectId={selectedProjectId}
      onSelectProject={setSelectedProjectId}
      onNewProject={() => go({ type: "navigate", view: "projects" })}
      activeKbs={activeKbs}
      onRemoveKb={(id) => setActiveKbs((list) => list.filter((kb) => kb.id !== id))}
    />
  );

  const renderMain = () => {
    if (isWorkspaceViewBlocked(activeView, liveExtras.features)) {
      return (
        <AdminManagedNotice
          sectionName={activeItem?.label ?? "This section"}
          onBackToChat={() => go({ type: "new-chat" })}
        />
      );
    }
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
        if (routeProjectId) {
          return (
            <ProjectWorkspace
              api={api}
              projectId={routeProjectId}
              onBack={() => onNavigatePath?.(pathForView("projects"))}
              onOpenChat={openRecent}
              onStartChat={startChatInProjectWithPrompt}
              onProjectUpdated={(updated) =>
                setProjectsOverride((prev) => upsertProject(prev ?? live.projects, updated))
              }
              onProjectDeleted={(id) => {
                setProjectsOverride((prev) => removeProject(prev ?? live.projects, id));
                if (selectedProjectId === id) setSelectedProjectId(null);
              }}
              onOpenAccountMemory={() => openSettingsAt("personalization", { memory: true })}
              onOpenAccountSettings={() => openSettingsAt("personalization")}
            />
          );
        }
        return (
          <ProjectsView
            projects={projects}
            api={api}
            onProjectsChange={setProjectsOverride}
            onOpenProject={(p) => onNavigatePath?.(pathForProject(p.id))}
            onStartChatInProject={startChatInProject}
          />
        );
      case "agents":
        return (
          <AgentsView
            api={api}
            onStartChatWithAgent={startChatWithAgent}
            onAgentsChanged={reloadExtras}
          />
        );
      case "prisms":
        return (
          <PrismsView
            api={api}
            onStartPrismBrief={startPrismBrief}
            {...(openPrismId ? { initialPrismId: openPrismId } : {})}
          />
        );
      case "tools":
        return <ToolsView api={api} />;
      case "knowledge":
        return <KnowledgeView api={api} onAskKnowledge={askKnowledge} />;
      case "chat":
        if (pendingChat) {
          return (
            <ChatOpening
              failure={opening.failure}
              onRetry={opening.retry}
              onNewChat={() => go({ type: "new-chat" })}
            />
          );
        }
        return hasThread ? (
          <ChatThreadView
            thread={thread}
            api={api}
            onRetry={retry}
            onEdit={retry}
            onApproveTool={async (req) => {
              const executed = await approveToolRequest(api, req, { execute: true });
              if (!executed) {
                send("Proceed with the approved tool call.", { prismIds: [], attachments: [] });
              }
              return executed;
            }}
            onDenyTool={(req) => denyToolRequest(api, req)}
            onSwitchAgent={agentSwitch.onSwitchAgent}
            fileUrl={(a) => api.fileContentUrl(a.contentUrl || a.id)}
            onSaveAsPrism={(block) => void openInPrism(block, chatTitle)}
            chatTitle={chatTitle}
            projectName={activeProject?.name ?? null}
            agentName={activeModeName}
            agentPhoto={(id) =>
              (id ? liveExtras.agents.find((a) => a.id === id) : activeAgent)?.avatarUrl
            }
            agentGlyph={activeAgent ? agentGlyph(activeAgent) : undefined}
            knowledgeActive={knowledgeActive}
            footer={composer}
            artifacts={{
              stateFor: artifacts.stateFor,
              onOpen: thread.incognito ? undefined : artifacts.open,
              onCloseCanvas: artifacts.close,
            }}
            canvas={
              artifacts.target ? (
                <PrismCanvasPane
                  api={api}
                  target={artifacts.target}
                  reloadKey={artifacts.reloadKey}
                  onClose={artifacts.close}
                  onExpand={openInStudio}
                  onFix={thread.incognito ? undefined : fixWithAi}
                  onSelectVersion={artifacts.selectVersion}
                  fileUrl={(url) => api.fileContentUrl(url)}
                />
              ) : null
            }
          />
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
        hiddenNavIds={hiddenNavIdsFor(liveExtras.features)}
        onNavigate={(id) => go({ type: "navigate", view: id })}
        onNewChat={() => go({ type: "new-chat" })}
        onOpenSettings={() => openSettingsAt("account")}
        onOpenBilling={() => openSettingsAt("billing")}
        onOpenUsage={() => openSettingsAt("usage")}
        creditsRemaining={edition === "cloud" ? liveExtras.credits : null}
        onOpenRecent={openRecent}
        activeChatId={pendingChat ?? (thread.incognito ? null : thread.chatId)}
        onSignOut={() => void signOut()}
        onRenameChat={recentEdits.rename}
        onDeleteChat={deleteChat}
      />
      <main className="main">
        <WorkspaceHeader
          incognito={incognito}
          onToggleIncognito={() => go({ type: "toggle-incognito" })}
          firstName={user.name}
          showIncognitoToggle={offersIncognito(activeView, hasThread || pendingChat !== null)}
        />
        <ViewStage key={activeView} view={activeView}>
          {renderMain()}
        </ViewStage>
      </main>
      <SettingsModal
        open={settingsOpen}
        onClose={() => {
          setSettingsOpen(false);
          setSettingsMemoryOpen(false);
        }}
        tab={settingsTab}
        onTabChange={(next) => {
          setSettingsTab(next);
          if (next !== "personalization") setSettingsMemoryOpen(false);
        }}
        initialMemoryOpen={settingsMemoryOpen}
        user={user}
        edition={edition}
        api={api}
      />
      {agentSwitch.dialog}
    </div>
  );
}
