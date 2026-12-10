import type { AgentDto, AiPolicyPromptsDto, RantaiApi } from "@rantai/api-client";
import { Button, Card, SelectMenu, Switch } from "@rantai/ui";
import { useId, useState } from "react";
import { failureCopy, useResource } from "../../../lib/resource";
import { loadAgents } from "../../agents/agentsApi";
import { whenLabel } from "../defaultBehaviour";

/** The locked rules, shown so admins know what instructions cannot change, and why. */
export function PlatformRulesCard({ prompts }: { prompts: AiPolicyPromptsDto }) {
  return (
    <Card
      headingLevel="h2"
      title="Platform rules"
      description="Every agent follows these. They keep canvases, knowledge search and sources working, so instructions can't change them."
    >
      <details className="aip-rules">
        <summary>
          Show {prompts.platformRules.length}{" "}
          {prompts.platformRules.length === 1 ? "rule" : "rules"}
        </summary>
        <ul>
          {prompts.platformRules.map((rule) => (
            <li key={rule.id} className="aip-rule">
              <span className="aip-default__title">{rule.title}</span>
              <span className="aip-default__status">{whenLabel(rule.when)}</span>
              <pre className="aip-default__body">{rule.text}</pre>
            </li>
          ))}
        </ul>
      </details>
    </Card>
  );
}

const published = (agents: AgentDto[]) => agents.filter((a) => a.publishedVersionId);

/**
 * The full instructions an agent receives, built by the server exactly as chat builds them.
 * `version` is the policy version, so the preview follows every save on the tab.
 */
export function PromptPreviewCard({
  api,
  prompts,
  version,
}: {
  api: RantaiApi;
  prompts: AiPolicyPromptsDto;
  version: number;
}) {
  const [agents] = useResource(loadAgents, api);
  const fallback = prompts.personas[0]?.agentId ?? "";
  const [picked, setPicked] = useState<string | null>(null);
  const [canvases, setCanvases] = useState(true);
  const [copied, setCopied] = useState(false);
  const switchId = useId();
  const agentId = picked ?? fallback;

  const options =
    agents.kind === "ready"
      ? published(agents.data).map((a) => ({ value: a.id, label: a.name }))
      : prompts.personas.map((p) => ({ value: p.agentId, label: p.name }));

  const [preview] = useResource(
    (key: string) =>
      key === "" ? Promise.resolve(null) : api.previewAdminPrompt({ agentId, canvases }),
    agentId === "" ? "" : `${agentId}|${canvases}|${version}`,
  );

  const copy = (text: string) => {
    void navigator.clipboard.writeText(text).then(
      () => {
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      },
      () => setCopied(false),
    );
  };

  return (
    <Card
      headingLevel="h2"
      title="Preview"
      description="The instructions an agent receives, with what's saved above. A real chat also carries the project, memory, files and sources."
    >
      <div className="aip-preview__bar">
        <SelectMenu
          ariaLabel="Agent to preview"
          value={agentId}
          options={options}
          onChange={setPicked}
        />
        <span className="aip-preview__switch">
          <Switch id={switchId} checked={canvases} onCheckedChange={setCanvases} />
          <label htmlFor={switchId}>Canvases on</label>
        </span>
        {preview.kind === "ready" && preview.data ? (
          <Button
            size="sm"
            variant="ghost"
            className="aip-preview__copy"
            onClick={() => copy(preview.data?.text ?? "")}
          >
            {copied ? "Copied" : "Copy"}
          </Button>
        ) : null}
      </div>
      {preview.kind === "loading" ? (
        <p className="aip-preview__state">Building the preview…</p>
      ) : preview.kind === "error" ? (
        <p className="aip-preview__state" role="alert">
          {failureCopy(preview.reason)}
        </p>
      ) : preview.data ? (
        <pre className="aip-default__body aip-preview__text">{preview.data.text}</pre>
      ) : (
        <p className="aip-preview__state">Publish an agent to preview it.</p>
      )}
    </Card>
  );
}
