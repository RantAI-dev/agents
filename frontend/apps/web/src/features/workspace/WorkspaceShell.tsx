import { EmptyState } from "@rantai/ui";
import { useReducer, useRef, useState } from "react";
import { type RantaiApi, editionOf, api as liveApi, useHealth } from "../../lib/api";
import { useResource } from "../../lib/resource";
import { SettingsModal } from "../settings/SettingsModal";
import type { SettingsTabId } from "../settings/tabs";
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
import { INITIAL_WORKSPACE, type WorkspaceAction, workspaceReducer } from "./incognito";

/** Phones start with the sidebar folded so the composer is visible. */
function startsCollapsed(): boolean {
  return (
    typeof window !== "undefined" && (window.matchMedia?.("(max-width: 760px)").matches ?? false)
  );
}

export function WorkspaceShell({ api = liveApi }: { api?: RantaiApi }) {
  const health = useHealth();
  const [collapsed, setCollapsed] = useState(startsCollapsed);
  const [{ incognito, view }, dispatch] = useReducer(workspaceReducer, INITIAL_WORKSPACE);
  const [thread, threadDispatch] = useReducer(threadReducer, emptyThread());
  const [sidebar] = useResource(() => loadSidebar(api), api);
  const [created, setCreated] = useState<RecentChat[]>([]);
  const streamRef = useRef<AbortController | null>(null);
  const [model, setModel] = useState("auto");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTabId>("account");
  const user = SAMPLE_USER;
  const activeItem = PRIMARY_NAV.find((n) => n.id === view);
  const live = sidebar.kind === "ready" ? sidebar.data : EMPTY_SIDEBAR;
  const recents = [...created, ...live.recents.filter((r) => !created.some((c) => c.id === r.id))];

  /** Every workspace transition starts a fresh chat; any in-flight stream is dropped. */
  const go = (action: WorkspaceAction) => {
    streamRef.current?.abort();
    streamRef.current = null;
    const next = workspaceReducer({ incognito, view }, action);
    threadDispatch({ type: "reset", incognito: next.incognito });
    dispatch(action);
  };

  const send = (text: string) => {
    if (thread.streaming) return;
    const controller = new AbortController();
    streamRef.current = controller;
    const input = { chatId: thread.chatId, incognito, text, model };
    void runChatTurn(api, input, threadDispatch, controller.signal).then((chat) => {
      if (chat) setCreated((list) => withCreatedChat(list, chat));
    });
  };

  const openRecent = (id: string) => {
    go({ type: "new-chat" });
    void api.getChat(id).then(
      (detail) => threadDispatch({ type: "load", thread: threadFromDetail(detail) }),
      () => undefined,
    );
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
    />
  );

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
        {activeItem?.id === "projects" && live.projects.length > 0 ? (
          <ProjectsView projects={live.projects} />
        ) : activeItem ? (
          <div className="main__placeholder">
            <EmptyState
              icon={activeItem.icon}
              title={`${activeItem.label} is on its way`}
              description="This space will open here soon. Start a new chat in the meantime."
            />
          </div>
        ) : hasThread ? (
          <div className="convo">
            <ChatThreadView thread={thread} />
            {composer}
          </div>
        ) : (
          composer
        )}
      </main>
      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        tab={settingsTab}
        onTabChange={setSettingsTab}
        user={user}
        edition={editionOf(health)}
        api={api}
      />
    </div>
  );
}
