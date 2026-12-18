import type {
  AgentDto,
  ChatAttachmentDto,
  ChatSessionDto,
  KbDto,
  ProjectDto,
} from "@rantai/api-client";
import { useEffect, useReducer, useState } from "react";
import { editionOf, api as liveApi, useHealth } from "../../lib/api";
import { useResource } from "../../lib/resource";
import { AgentsView } from "../agents/AgentsView";
import { agentGlyph } from "../agents/aiDraft";
import { offSwitchFor, useOffAgents } from "../agents/useOffAgents";
import { imageHandlers } from "../images/ImageGenerationCard";
import { KnowledgeView } from "../knowledge/KnowledgeView";
import { PrismCanvasPane } from "../prisms/PrismCanvasPane";
import type { PromptBriefInput } from "../prisms/PrismsGallery";
import { PrismsView } from "../prisms/PrismsView";
import { PrismChatContext } from "../prisms/prismChat";
import { invalidateRenderCacheForSignOut } from "../prisms/prismRuntime";
import { ProjectWorkspace } from "../projects/ProjectWorkspace";
import { SearchView } from "../search/SearchView";
import { SettingsModal } from "../settings/SettingsModal";
import { applyPreferences, prismsEnabled, readPreferences } from "../settings/preferences";
import type { SettingsTabId } from "../settings/tabs";
import { ToolsView } from "../tools/ToolsView";
import { approveToolRequest, denyToolRequest } from "../tools/tools";
import { ChatThreadView } from "./ChatThreadView";
import { Composer } from "./Composer";
import { ProjectsView, removeProject, upsertProject } from "./ProjectsView";
import { Sidebar } from "./Sidebar";
import { useAgentSwitch } from "./SwitchAgent";
import { ViewStage } from "./ViewStage";
import { WorkspaceHeader } from "./WorkspaceHeader";
import { chatArtifactHandlers } from "./chatArtifactHandlers";
import { useChatContext } from "./chatContext";
import {
  EMPTY_SIDEBAR,
  emptyThread,
  loadSidebar,
  threadFromDetail,
  threadReducer,
  withCreatedChat,
} from "./chatThread";
import { type TurnInput, focusPrismFor, rejoinChatRun, retryExtras, runChatTurn } from "./chatTurn";
import { useCurrentUser } from "./currentUser";
import { PRIMARY_NAV, type RecentChat } from "./data";
import {
  INITIAL_WORKSPACE,
  type WorkspaceAction,
  offersIncognito,
  startsCollapsed,
  workspaceReducer,
} from "./incognito";
import { type PrismBlock, openBlock } from "./openInPrism";
import { useRecentEdits } from "./recentEdits";
import { readsKnowledge, turnTarget } from "./turnTarget";
import { useAgentModel } from "./useAgentModel";
import { useAnswerStream } from "./useAnswerStream";
import { useChatArtifacts } from "./useChatArtifacts";
import { usePrismChat } from "./usePrismChat";
import { ChatOpening, pendingChatId, useRouteChat } from "./useRouteChat";
import {
  AdminManagedNotice,
  EMPTY_EXTRAS,
  hiddenNavIdsFor,
  isWorkspaceViewBlocked,
  loadWorkspaceExtras,
} from "./workspaceFeatures";
import type { ShellSendExtras, WorkspaceShellProps } from "./workspaceShellProps";
import * as url from "./workspaceUrl";
export type { WorkspaceShellProps } from "./workspaceShellProps";

export function WorkspaceShell({
  api = liveApi,
  routeView,
  routeChatId = null,
  routeProjectId = null,
  routeKnowledge,
  routePrismId = null,
  onNavigatePath,
}: WorkspaceShellProps) {
  const health = useHealth();
  const edition = editionOf(health);
  const [collapsed, setCollapsed] = useState(startsCollapsed);
  const [{ incognito, view }, dispatch] = useReducer(workspaceReducer, {
    ...INITIAL_WORKSPACE,
    view: routeView ?? INITIAL_WORKSPACE.view,
  });
  const [thread, toThread] = useReducer(threadReducer, emptyThread());
  const artifacts = useChatArtifacts(api, thread);
  const [sidebar] = useResource(() => loadSidebar(api), api);
  const [extras, reloadExtras] = useResource(() => loadWorkspaceExtras(api), api);
  const [projectsOverride, setProjectsOverride] = useState<ProjectDto[] | null>(null);
  const [created, setCreated] = useState<RecentChat[]>([]);
  const answer = useAnswerStream(api, toThread);
  const threadDispatch = answer.dispatch;
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(null);
  const [activeKbs, setActiveKbs] = useState<KbDto[]>([]);
  const chatCtx = useChatContext();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTabId>("account");
  const [settingsMemoryOpen, setSettingsMemoryOpen] = useState(false);
  const recentEdits = useRecentEdits(api);
  const user = useCurrentUser(api, () => onNavigatePath?.("/login", true));
  const activeView = routeView ?? view;
  const activeItem = PRIMARY_NAV.find((n) => n.id === activeView);
  const live = sidebar.kind === "ready" ? sidebar.data : EMPTY_SIDEBAR;
  const liveExtras = extras.kind === "ready" ? extras.data : EMPTY_EXTRAS;
  const off = useOffAgents(api);
  const {
    chatMode,
    setChatMode,
    defaultJustChat,
    defaultKnowledge,
    activeAgent,
    isOff,
    leaveOffAgent,
    model,
    modelChosen,
    chooseModel,
    selectedAgentId,
    restoreAgent,
    selectAgent,
    chooseAgent,
  } = useAgentModel(liveExtras.agents, off);
  const projects = projectsOverride ?? live.projects;
  const recents = recentEdits.apply([
    ...created,
    ...live.recents.filter((r) => !created.some((c) => c.id === r.id)),
  ]);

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
      toThread({ type: "reset", incognito: false });
    }
  }, [activeView, routeChatId, thread.chatId, thread.incognito, thread.streaming]);

  const pendingChat = pendingChatId({
    onChatView: activeView === "chat",
    routeChatId,
    threadChatId: thread.chatId,
  });
  const opening = useRouteChat(api, pendingChat, (detail, askedAt) => {
    answer.leave();
    // Back can land on a saved chat while Incognito is still on.
    if (incognito) dispatch({ type: "new-chat" });
    setSelectedProjectId(detail.session.projectId ?? null);
    restoreAgent(detail.session);
    threadDispatch({ type: "load", thread: threadFromDetail(detail, askedAt) });
    if (detail.activeRunId) {
      const run = { chatId: detail.session.id, runId: detail.activeRunId };
      void rejoinChatRun(api, run, threadDispatch, answer.watch());
    }
  });

  /** Every workspace transition starts a fresh chat; any in-flight stream is dropped. */
  const go = (action: WorkspaceAction) => {
    artifacts.close();
    prismChat.cancel();
    answer.leave();
    const next = workspaceReducer({ incognito, view: activeView }, action);
    leaveOffAgent();
    if (next.incognito || action.type === "new-chat") {
      setSelectedProjectId(null);
    }
    if (next.incognito) {
      setActiveKbs([]);
    }
    threadDispatch({ type: "reset", incognito: next.incognito });
    chatCtx.reset();
    dispatch(action);
    onNavigatePath?.(url.pathForView(next.view));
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
  const startTurn = (input: TurnInput) => {
    const onCreated = (chat: ChatSessionDto, left: boolean) => {
      setCreated((list) => withCreatedChat(list, chat));
      if (!chat.isIncognito && !left) onNavigatePath?.(url.pathForChat(chat.id), true);
    };
    void runChatTurn(api, input, threadDispatch, answer.watch(), onCreated, answer.session());
  };

  const send = (text: string, extras: ShellSendExtras = { prismIds: [] }) => {
    if (thread.streaming || pendingChat) return;
    startTurn({
      chatId: thread.chatId,
      incognito,
      text,
      ...targetFields(),
      projectId: incognito ? null : selectedProjectId,
      kbIds: incognito ? [] : activeKbs.map((kb) => kb.id),
      prismIds: extras.prismIds,
      ...(extras.prismRefs?.length ? { prismRefs: extras.prismRefs } : {}),
      prismIntent: extras.prismIntent,
      focusPrism: focusPrismFor(artifacts.target, extras),
      retryOf: extras.retryOf,
      prismsEnabled: extras.prismsEnabled ?? (Boolean(extras.prismIntent) || prismsEnabled()),
      attachments: extras.attachments ?? [],
      assetSelections: extras.assetSelections ?? [],
      toolIds: chatCtx.toolIds,
      designSystemId: chatCtx.designSystem?.id ?? null,
      useMemory: chatCtx.useMemory && !incognito,
    });
  };

  const openRecent = (id: string) => {
    if (activeView === "chat" && thread.chatId === id) return;
    answer.leave();
    // A thread nobody watches would stay half-written; opening its chat again loads it afresh.
    if (thread.streaming) threadDispatch({ type: "reset", incognito: false });
    dispatch({ type: "new-chat" });
    onNavigatePath?.(url.pathForChat(id));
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
    startTurn({
      chatId: null,
      incognito: false,
      text: prompt,
      ...targetFields(),
      projectId: project.id,
      prismsEnabled: prismsEnabled(),
      toolIds: chatCtx.toolIds,
      designSystemId: chatCtx.designSystem?.id ?? null,
      useMemory: chatCtx.useMemory,
    });
  };

  const askKnowledge = (kb: KbDto) => {
    go({ type: "new-chat" });
    selectAgent(defaultKnowledge?.id ?? null);
    setChatMode("knowledge-chat");
    setActiveKbs((prev) => (prev.some((x) => x.id === kb.id) ? prev : [...prev, kb]));
  };

  /** Prompt-first creation from Prisms gallery/templates: starts a fresh chat and streams into the split canvas. */
  const startPrismBrief = ({ prompt, designSystemId, kind }: PromptBriefInput) => {
    go({ type: "new-chat" });
    startTurn({
      chatId: null,
      incognito: false,
      text: prompt,
      ...targetFields(),
      projectId: null,
      prismIntent: { create: kind ? { kind } : {} },
      prismsEnabled: true,
      toolIds: chatCtx.toolIds,
      designSystemId,
      useMemory: chatCtx.useMemory,
    });
  };

  const openSettingsAt = (tab: SettingsTabId, opts?: { memory?: boolean }) => {
    setSettingsTab(tab);
    setSettingsMemoryOpen(Boolean(opts?.memory));
    setSettingsOpen(true);
  };

  useEffect(() => {
    void api
      .getPersonalization()
      .then((p) => applyPreferences(readPreferences(p.preferencesJson)))
      .catch(() => undefined);
  }, [api]);

  const signOut = async () => {
    invalidateRenderCacheForSignOut();
    answer.signOut();
    await api.logout().catch(() => undefined);
    onNavigatePath?.("/login", true);
  };

  const deleteChat = async (id: string) => {
    if (!(await recentEdits.remove(id))) return;
    setCreated((list) => list.filter((c) => c.id !== id));
    if (thread.chatId === id) go({ type: "new-chat" });
  };

  const retry = (prompt: string, attachments?: readonly ChatAttachmentDto[], retryOf?: string) =>
    send(prompt, retryExtras(thread.messages, prompt, attachments, retryOf, prismsEnabled()));
  const editPrompt = (prompt: string, attachments: readonly ChatAttachmentDto[] = []) =>
    send(prompt, { prismIds: [], attachments: [...attachments] });
  const agentSwitch = useAgentSwitch({
    api,
    thread,
    agents: liveExtras.agents.filter((a) => !isOff(a.id)),
    onPinned: chooseAgent,
    onRetry: retry,
  });

  const toggleKb = (kb: KbDto) =>
    setActiveKbs((list) =>
      list.some((x) => x.id === kb.id) ? list.filter((x) => x.id !== kb.id) : [...list, kb],
    );

  /** Saves the fenced block as a Prism and opens it beside the chat; the thread stays put. */
  const openInPrism = async (messageId: string, block: PrismBlock, title: string | null) => {
    if (!thread.chatId) return;
    const made = await openBlock(api, thread.chatId, messageId, block, title);
    artifacts.openPrism(made.prismId, made.version);
  };

  const openInStudio = (prismId: string) => {
    dispatch({ type: "navigate", view: "prisms" });
    onNavigatePath?.(url.pathForPrism(prismId));
  };

  const prismChat = usePrismChat({
    api,
    thread,
    dispatch: threadDispatch,
    artifacts,
    send,
    inChat: activeView === "chat",
    routeChatId,
    location: JSON.stringify([activeView, routeChatId, routePrismId]),
    navigate: (id) => (id ? openRecent(id) : go({ type: "new-chat" })),
    created: (session) => setCreated((list) => withCreatedChat(list, session)),
  });

  const hasThread = thread.messages.length > 0 || !!artifacts.target || !!prismChat.notice;
  const activeProject = projects.find((p) => p.id === selectedProjectId) ?? null;
  const activeModeName =
    activeAgent?.name ?? (chatMode === "knowledge-chat" ? "Knowledge Chat" : "Just Chat");
  const knowledgeActive =
    activeKbs.length > 0 ||
    (activeAgent ? readsKnowledge(activeAgent) : chatMode === "knowledge-chat");
  const chatTitle = recents.find((r) => r.id === thread.chatId)?.title ?? null;
  const composer = (
    <Composer
      incognito={incognito}
      firstName={user.name}
      chatMode={chatMode}
      onChatModeChange={setChatMode}
      model={model}
      onModelChange={chooseModel}
      onSend={prismChat.send}
      chatId={thread.incognito ? null : thread.chatId}
      editTarget={prismChat.notice}
      onStop={answer.stop}
      api={api}
      context={chatCtx}
      onToggleKb={toggleKb}
      docked={hasThread}
      busy={thread.streaming}
      stopping={thread.stopping}
      agents={liveExtras.agents}
      selectedAgentId={selectedAgentId}
      onSelectAgent={selectAgent}
      isAgentOff={isOff}
      onTurnAgentOn={(id) => off?.set(id, false)}
      onManageAgents={
        isWorkspaceViewBlocked("agents", liveExtras.features)
          ? undefined
          : () => go({ type: "navigate", view: "agents" })
      }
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
              onBack={() => onNavigatePath?.(url.pathForView("projects"))}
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
            onOpenProject={(p) => onNavigatePath?.(url.pathForProject(p.id))}
            onStartChatInProject={startChatInProject}
          />
        );
      case "agents":
        return (
          <AgentsView
            api={api}
            onStartChatWithAgent={startChatWithAgent}
            onAgentsChanged={reloadExtras}
            off={off}
          />
        );
      case "prisms":
        return (
          <PrismsView
            api={api}
            onStartPrismBrief={startPrismBrief}
            {...url.prismRoute(routePrismId, onNavigatePath)}
          />
        );
      case "tools":
        return <ToolsView api={api} />;
      case "knowledge":
        return (
          <KnowledgeView
            api={api}
            onAskKnowledge={askKnowledge}
            {...url.knowledgeRoute(routeKnowledge, onNavigatePath)}
          />
        );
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
            onEdit={editPrompt}
            onApproveTool={async (req) => {
              const executed = await approveToolRequest(api, req, { execute: true });
              if (!executed) {
                send("Proceed with the approved tool call.", { prismIds: [], attachments: [] });
              }
              return executed;
            }}
            onDenyTool={(req) => denyToolRequest(api, req)}
            imageGeneration={imageHandlers(api, thread, send, activeProject)}
            onScore={answer.scorerIn(thread)}
            onSwitchAgent={agentSwitch.onSwitchAgent}
            offSwitch={(id) => offSwitchFor(off, id, defaultJustChat?.id)}
            fileUrl={(a) => api.fileContentUrl(a.contentUrl || a.id)}
            onSaveAsPrism={(messageId, block) => openInPrism(messageId, block, chatTitle)}
            chatTitle={chatTitle}
            projectName={activeProject?.name ?? null}
            agentName={activeModeName}
            agentPhoto={(id) =>
              (id ? liveExtras.agents.find((a) => a.id === id) : activeAgent)?.avatarUrl
            }
            agentGlyph={activeAgent ? agentGlyph(activeAgent) : undefined}
            knowledgeActive={knowledgeActive}
            footer={composer}
            artifacts={chatArtifactHandlers(api, thread, artifacts)}
            canvas={
              artifacts.target ? (
                <PrismCanvasPane
                  api={api}
                  target={artifacts.target}
                  reloadKey={artifacts.reloadKey}
                  onClose={() => {
                    prismChat.cancel();
                    artifacts.close();
                  }}
                  onExpand={openInStudio}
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
          <PrismChatContext.Provider value={incognito ? null : prismChat.chat}>
            {renderMain()}
          </PrismChatContext.Provider>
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
