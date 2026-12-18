import type { RantaiApi } from "../../lib/api";
import type { KnowledgePlace } from "../knowledge/KnowledgeView";
import type { WorkspaceView } from "./incognito";

export interface WorkspaceShellProps {
  api?: RantaiApi;
  /** Route-driven active destination (e.g. `/agents`, `/tools`). */
  routeView?: WorkspaceView;
  /** Route-driven chat session ID (e.g. `/chat/:chatId`). */
  routeChatId?: string | null;
  /** Route-driven project ID (e.g. `/projects/:projectId`). */
  routeProjectId?: string | null;
  /** Route-driven knowledge base and document (`/knowledge/:kbId/:docId`). */
  routeKnowledge?: KnowledgePlace;
  /** Route-driven open Prism (`/prisms/:prismId`). */
  routePrismId?: string | null;
  /** Syncs workspace navigation into the URL router. */
  onNavigatePath?: (to: string, replace?: boolean) => void;
}
