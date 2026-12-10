import { Button, Icon } from "@rantai/ui";
import type { RantaiApi } from "../../../lib/api";
import { AgentsView } from "../../agents/AgentsView";
import { PageHead } from "./PageHead";

/** Admin Agents: the same live agents CRUD as the workspace, under the console's own header. */
export function AgentsSection({
  api,
  openAgentId,
  onOpenChat,
}: {
  api: RantaiApi;
  openAgentId?: string | undefined;
  onOpenChat: () => void;
}) {
  return (
    <div className="adm-embed">
      <AgentsView
        api={api}
        chrome="embedded"
        openAgentId={openAgentId}
        onStartChatWithAgent={() => onOpenChat()}
        renderHead={(create) => (
          <PageHead
            title="Agents"
            description="Build, evaluate and publish the agents your workspace chats with."
            actions={
              <Button
                variant="primary"
                size="sm"
                icon={<Icon name="plus" size={15} />}
                onClick={create}
              >
                New agent
              </Button>
            }
          />
        )}
      />
    </div>
  );
}
