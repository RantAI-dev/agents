import { Button, Icon } from "@rantai/ui";
import type { RantaiApi } from "../../../lib/api";
import { KnowledgeView } from "../../knowledge/KnowledgeView";
import { PageHead } from "./PageHead";

/** Admin Console Knowledge section — shares the exact same live workspace KB, document & RBAC CRUD. */
export function KnowledgeSection({
  api,
  onOpenChat,
  onOpenUserKnowledge,
}: {
  api: RantaiApi;
  onOpenChat: () => void;
  onOpenUserKnowledge?: () => void;
}) {
  return (
    <>
      <PageHead
        title="Knowledge Bases"
        description="Manage workspace knowledge bases, document ingestion, corpus connectors, and access grants. Changes sync in real time with user space."
        actions={
          onOpenUserKnowledge ? (
            <Button
              size="sm"
              variant="secondary"
              icon={<Icon name="external" size={14} />}
              onClick={onOpenUserKnowledge}
            >
              Open in workspace
            </Button>
          ) : null
        }
      />
      <div className="adm-embed">
        <KnowledgeView api={api} onAskKnowledge={() => onOpenChat()} />
      </div>
    </>
  );
}
