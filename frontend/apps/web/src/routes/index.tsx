import { useNavigate, useRouterState } from "@tanstack/react-router";
import { WorkspaceShell } from "../features/workspace/WorkspaceShell";
import { routeTargetFromPath } from "../features/workspace/workspaceUrl";

export function IndexRoute() {
  const location = useRouterState({ select: (state) => state.location });
  const navigate = useNavigate();
  const baseTarget = routeTargetFromPath(location.pathname);
  const viewParam =
    typeof location.search === "object" && location.search !== null && "view" in location.search
      ? String((location.search as Record<string, unknown>).view ?? "")
      : new URLSearchParams(typeof location.searchStr === "string" ? location.searchStr : "").get(
          "view",
        );
  const routeView = viewParam === "tools" ? "tools" : baseTarget.view;
  return (
    <WorkspaceShell
      routeView={routeView}
      routeChatId={baseTarget.chatId}
      routeProjectId={baseTarget.projectId}
      routeKnowledge={{ kbId: baseTarget.kbId, docId: baseTarget.docId }}
      routePrismId={baseTarget.prismId}
      onNavigatePath={(to, replace) => void navigate({ to, ...(replace ? { replace } : {}) })}
    />
  );
}
