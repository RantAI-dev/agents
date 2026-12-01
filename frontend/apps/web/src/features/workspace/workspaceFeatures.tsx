import type { AgentDto, WorkspaceFeaturesDto } from "@rantai/api-client";
import { Button, EmptyState } from "@rantai/ui";
import type { RantaiApi } from "../../lib/api";
import { settle } from "../../lib/resource";
import type { NavItem } from "./data";
import type { WorkspaceView } from "./incognito";

export interface WorkspaceExtras {
  agents: AgentDto[];
  credits: number | null;
  features: WorkspaceFeaturesDto | null;
}

export const EMPTY_EXTRAS: WorkspaceExtras = { agents: [], credits: null, features: null };

export async function loadWorkspaceExtras(api: RantaiApi): Promise<WorkspaceExtras> {
  const [agents, credits, features] = await Promise.all([
    settle(() => api.listAgents()),
    settle(() => api.getBillingCredits()),
    settle(() => api.getWorkspaceFeatures()),
  ]);
  return {
    agents: agents.kind === "ready" ? agents.data.data : [],
    credits: credits.kind === "ready" ? credits.data.totalRemaining : null,
    features: features.kind === "ready" ? features.data : null,
  };
}

/** Nav items hidden from non-admin members based on workspace feature gates. */
export function hiddenNavIdsFor(
  features: WorkspaceFeaturesDto | null | undefined,
): ReadonlySet<NavItem["id"]> {
  if (!features || features.isAdmin) return new Set();
  const hidden = new Set<NavItem["id"]>();
  if (!features.canAccessAgentsPage) hidden.add("agents");
  if (!features.canAccessToolsPage) hidden.add("tools");
  if (!features.canAccessKnowledgePage) hidden.add("knowledge");
  if (!features.canAccessPrismsPage) hidden.add("prisms");
  return hidden;
}

export function isWorkspaceViewBlocked(
  view: WorkspaceView,
  features: WorkspaceFeaturesDto | null | undefined,
): boolean {
  if (!features || features.isAdmin) return false;
  if (view === "agents") return !features.canAccessAgentsPage;
  if (view === "tools") return !features.canAccessToolsPage;
  if (view === "knowledge") return !features.canAccessKnowledgePage;
  if (view === "prisms") return !features.canAccessPrismsPage;
  return false;
}

export function AdminManagedNotice({
  sectionName,
  onBackToChat,
}: {
  sectionName: string;
  onBackToChat: () => void;
}) {
  return (
    <div className="tl-page">
      <EmptyState
        icon="lock"
        title={`${sectionName} is managed by your workspace admin`}
        description="Your organization has restricted this workspace section to admins. You can continue using published agents and tools in Chat."
        action={
          <Button size="sm" variant="primary" onClick={onBackToChat}>
            Back to Chat
          </Button>
        }
      />
    </div>
  );
}
