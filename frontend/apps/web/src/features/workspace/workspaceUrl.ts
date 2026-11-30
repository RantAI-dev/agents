import type { WorkspaceView } from "./incognito";

export interface WorkspaceRouteTarget {
  view: WorkspaceView;
  chatId: string | null;
  projectId: string | null;
}

const VIEW_PATHS: Record<Exclude<WorkspaceView, "chat">, string> = {
  search: "/search",
  projects: "/projects",
  agents: "/agents",
  prisms: "/prisms",
  tools: "/tools",
  knowledge: "/knowledge",
};

/** Maps a workspace view to its canonical URL path. */
export function pathForView(view: WorkspaceView): string {
  if (view === "chat") return "/";
  return VIEW_PATHS[view];
}

/** Maps a persisted (non-incognito) chat ID to its URL path. */
export function pathForChat(chatId: string): string {
  return `/chat/${encodeURIComponent(chatId)}`;
}

/** Maps a project ID to its dedicated Project Workspace URL path. */
export function pathForProject(projectId: string): string {
  return `/projects/${encodeURIComponent(projectId)}`;
}

/** Parses a browser pathname into the active workspace view and optional chat/project ID. */
export function routeTargetFromPath(pathname: string): WorkspaceRouteTarget {
  const clean = pathname.replace(/\/+$/, "") || "/";
  if (clean === "/") return { view: "chat", chatId: null, projectId: null };
  if (clean.startsWith("/chat/")) {
    const raw = clean.slice("/chat/".length);
    if (raw && !raw.includes("/")) {
      try {
        return { view: "chat", chatId: decodeURIComponent(raw), projectId: null };
      } catch {
        return { view: "chat", chatId: null, projectId: null };
      }
    }
    return { view: "chat", chatId: null, projectId: null };
  }
  if (clean.startsWith("/projects/")) {
    const raw = clean.slice("/projects/".length);
    if (raw && !raw.includes("/")) {
      try {
        return { view: "projects", chatId: null, projectId: decodeURIComponent(raw) };
      } catch {
        return { view: "projects", chatId: null, projectId: null };
      }
    }
    return { view: "projects", chatId: null, projectId: null };
  }
  for (const [view, path] of Object.entries(VIEW_PATHS) as [
    Exclude<WorkspaceView, "chat">,
    string,
  ][]) {
    if (clean === path || clean.startsWith(`${path}/`)) {
      return { view, chatId: null, projectId: null };
    }
  }
  return { view: "chat", chatId: null, projectId: null };
}
