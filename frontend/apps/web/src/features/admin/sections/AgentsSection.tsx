import { Button, Icon } from "@rantai/ui";
import type { RantaiApi } from "../../../lib/api";
import { AgentsView } from "../../agents/AgentsView";
import { PageHead } from "./PageHead";

/** Admin Console Agents section — shares the exact same live workspace Agents CRUD & MCP Profiles. */
export function AgentsSection({
  api,
  onOpenChat,
  onOpenUserAgents,
}: {
  api: RantaiApi;
  onOpenChat: () => void;
  onOpenUserAgents?: () => void;
}) {
  return (
    <>
      <PageHead
        title="Agents"
        description="Create, configure MCP profiles, evaluate, and publish workspace agents. Changes sync in real time with user space."
        actions={
          onOpenUserAgents ? (
            <Button
              size="sm"
              variant="secondary"
              icon={<Icon name="external" size={14} />}
              onClick={onOpenUserAgents}
            >
              Open in workspace
            </Button>
          ) : null
        }
      />
      <div className="adm-embed">
        <AgentsView api={api} onStartChatWithAgent={() => onOpenChat()} />
      </div>
    </>
  );
}
