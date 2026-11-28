import { EmptyState } from "@rantai/ui";
import { useReducer, useState } from "react";
import { editionOf, useHealth } from "../../lib/api";
import { SettingsModal } from "../settings/SettingsModal";
import type { SettingsTabId } from "../settings/tabs";
import { Composer } from "./Composer";
import { Sidebar } from "./Sidebar";
import { WorkspaceHeader } from "./WorkspaceHeader";
import { PRIMARY_NAV, SAMPLE_RECENTS, SAMPLE_USER } from "./data";
import { INITIAL_WORKSPACE, workspaceReducer } from "./incognito";

/** Phones start with the sidebar folded so the composer is visible. */
function startsCollapsed(): boolean {
  return (
    typeof window !== "undefined" && (window.matchMedia?.("(max-width: 760px)").matches ?? false)
  );
}

export function WorkspaceShell() {
  const health = useHealth();
  const [collapsed, setCollapsed] = useState(startsCollapsed);
  const [{ incognito, view }, dispatch] = useReducer(workspaceReducer, INITIAL_WORKSPACE);
  const [model, setModel] = useState("auto");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTabId>("account");
  const user = SAMPLE_USER;
  const activeItem = PRIMARY_NAV.find((n) => n.id === view);

  return (
    <div className="shell">
      <Sidebar
        user={user}
        recents={SAMPLE_RECENTS}
        collapsed={collapsed}
        onToggleCollapsed={() => setCollapsed((v) => !v)}
        activeNav={activeItem?.id ?? null}
        onNavigate={(id) => dispatch({ type: "navigate", view: id })}
        onNewChat={() => dispatch({ type: "new-chat" })}
        onOpenSettings={() => setSettingsOpen(true)}
      />
      <main className="main">
        <WorkspaceHeader
          incognito={incognito}
          onToggleIncognito={() => dispatch({ type: "toggle-incognito" })}
          health={health}
          firstName={user.name}
        />
        {activeItem ? (
          <div className="main__placeholder">
            <EmptyState
              icon={activeItem.icon}
              title={`${activeItem.label} is on its way`}
              description="This space will open here soon. Start a new chat in the meantime."
            />
          </div>
        ) : (
          <Composer
            incognito={incognito}
            firstName={user.name}
            model={model}
            onModelChange={setModel}
          />
        )}
      </main>
      <SettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        tab={settingsTab}
        onTabChange={setSettingsTab}
        user={user}
        edition={editionOf(health)}
      />
    </div>
  );
}
