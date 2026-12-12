import type { RantaiApi } from "@rantai/api-client";
import { useResource } from "../../lib/resource";

/** Example prompts admins added for this agent. Read-only: they live in AI policy, not here. */
export function WorkspaceExamples({ api, agentId }: { api: RantaiApi; agentId: string }) {
  const [res] = useResource((id: string) => api.listAgentRoutingExamples(id), agentId);
  const examples = res.kind === "ready" ? res.data.data : [];
  if (examples.length === 0) return null;
  return (
    <div className="ag-field">
      <span>Added by your workspace</span>
      <span className="ag-hint">
        Admins added these to improve routing. They can remove them in AI policy.
      </span>
      <ul className="ag-list">
        {examples.map((e) => (
          <li key={e.id} className="ag-list__row">
            <span className="ag-list__text">{e.text}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}
