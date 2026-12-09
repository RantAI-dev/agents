import { Button, Icon } from "@rantai/ui";
import type { RantaiApi } from "../../../lib/api";
import { KnowledgeView } from "../../knowledge/KnowledgeView";
import { PageHead } from "./PageHead";

/** Admin Knowledge: the same live KB, document and sharing CRUD as the workspace. */
export function KnowledgeSection({ api, onOpenChat }: { api: RantaiApi; onOpenChat: () => void }) {
  return (
    <div className="adm-embed">
      <KnowledgeView
        api={api}
        chrome="embedded"
        onAskKnowledge={() => onOpenChat()}
        renderHead={(create) => (
          <PageHead
            title="Knowledge"
            description="Knowledge bases, their documents, and who can use them."
            actions={
              <Button
                variant="primary"
                size="sm"
                icon={<Icon name="plus" size={15} />}
                onClick={create}
              >
                New knowledge base
              </Button>
            }
          />
        )}
      />
    </div>
  );
}
