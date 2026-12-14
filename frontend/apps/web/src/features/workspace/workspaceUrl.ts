import type { KnowledgePlace, KnowledgeRoute } from "../knowledge/KnowledgeView";
import type { WorkspaceView } from "./incognito";

export interface WorkspaceRouteTarget {
  view: WorkspaceView;
  chatId: string | null;
  projectId: string | null;
  kbId: string | null;
  docId: string | null;
  prismId: string | null;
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

/** Maps the open Prism, or the gallery when none is, to its URL path. */
export function pathForPrism(prismId: string | null): string {
  return prismId ? `${VIEW_PATHS.prisms}/${encodeURIComponent(prismId)}` : VIEW_PATHS.prisms;
}

/** Maps an open knowledge base, and the document open in it, to its URL path. */
export function pathForKnowledge(kbId: string | null, docId: string | null = null): string {
  if (!kbId) return VIEW_PATHS.knowledge;
  const base = `${VIEW_PATHS.knowledge}/${encodeURIComponent(kbId)}`;
  return docId ? `${base}/${encodeURIComponent(docId)}` : base;
}

/** Ties the knowledge view to the address bar; without a router it keeps its own place. */
export function knowledgeRoute(
  place: KnowledgePlace | undefined,
  navigate: ((to: string, replace?: boolean) => void) | undefined,
): { route?: KnowledgeRoute } {
  if (!place || !navigate) return {};
  const hrefFor = (to: KnowledgePlace) => pathForKnowledge(to.kbId, to.docId);
  return { route: { place, hrefFor, go: (to, replace) => navigate(hrefFor(to), replace) } };
}

/** The same for the Prisms view. */
export function prismRoute(
  prismId: string | null,
  navigate: ((to: string) => void) | undefined,
): { prismId?: string | null; onOpen?: (prismId: string | null) => void } {
  return navigate ? { prismId, onOpen: (id) => navigate(pathForPrism(id)) } : {};
}

/** The decoded path segments, or none when one is malformed. */
function segments(path: string): string[] {
  try {
    return path.split("/").filter(Boolean).map(decodeURIComponent);
  } catch {
    return [];
  }
}

function target(
  view: WorkspaceView,
  ids: Partial<Omit<WorkspaceRouteTarget, "view">> = {},
): WorkspaceRouteTarget {
  return { view, chatId: null, projectId: null, kbId: null, docId: null, prismId: null, ...ids };
}

/** Parses a browser pathname into the active workspace view and what is open in it. */
export function routeTargetFromPath(pathname: string): WorkspaceRouteTarget {
  const clean = pathname.replace(/\/+$/, "") || "/";
  if (clean === "/") return target("chat");
  const [head, first = null, second = null, ...rest] = segments(clean);
  if (head === "chat") return target("chat", { chatId: second ? null : first });
  if (head === "projects") return target("projects", { projectId: second ? null : first });
  if (head === "prisms") return target("prisms", { prismId: second ? null : first });
  if (head === "knowledge") {
    return target("knowledge", rest.length > 0 ? {} : { kbId: first, docId: second });
  }
  for (const [view, path] of Object.entries(VIEW_PATHS) as [
    Exclude<WorkspaceView, "chat">,
    string,
  ][]) {
    if (clean === path || clean.startsWith(`${path}/`)) return target(view);
  }
  return target("chat");
}
