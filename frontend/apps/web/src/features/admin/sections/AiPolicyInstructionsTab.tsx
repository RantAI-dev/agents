import type { RantaiApi } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { failureCopy, useResource } from "../../../lib/resource";
import { DefaultBehaviourCard } from "./AiPolicyDefaults";
import { InstructionsCard } from "./AiPolicyInstructions";
import { PlatformRulesCard, PromptPreviewCard } from "./AiPolicyPreview";
import type { PolicyEditor } from "./AiPolicySection";

/**
 * Admin → AI policy → Instructions, top to bottom: the organization's own text, RantAI's
 * defaults, the locked rules, and the assembled result. Reloads after every policy save.
 */
export function InstructionsTab({
  api,
  editor,
  version,
}: {
  api: RantaiApi;
  editor: PolicyEditor;
  version: number;
}) {
  const [prompts, reload] = useResource(() => api.getAdminAiPolicyPrompts(), version);
  return (
    <>
      <InstructionsCard editor={editor} />
      {prompts.kind === "ready" ? (
        <>
          <DefaultBehaviourCard prompts={prompts.data} editor={editor} />
          <PlatformRulesCard prompts={prompts.data} />
          <PromptPreviewCard api={api} prompts={prompts.data} version={version} />
        </>
      ) : prompts.kind === "error" ? (
        <div className="adm-alert" role="alert">
          <span>{failureCopy(prompts.reason)}</span>
          <Button size="sm" variant="ghost" onClick={reload}>
            Retry
          </Button>
        </div>
      ) : null}
    </>
  );
}
