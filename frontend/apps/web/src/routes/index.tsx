import { useNavigate, useRouterState } from "@tanstack/react-router";
import { WorkspaceShell } from "../features/workspace/WorkspaceShell";
import { routeTargetFromPath } from "../features/workspace/workspaceUrl";

export function IndexRoute() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const navigate = useNavigate();
  const target = routeTargetFromPath(pathname);
  return (
    <WorkspaceShell
      routeView={target.view}
      routeChatId={target.chatId}
      routeProjectId={target.projectId}
      onNavigatePath={(to, replace) => void navigate({ to, ...(replace ? { replace } : {}) })}
    />
  );
}
