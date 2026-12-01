import type { McpPolicyDto } from "@rantai/api-client";
import { Button, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import { CREDENTIAL_MODES, EMPTY_SERVER_DRAFT, type ServerDraft, serverRequest } from "./tools";

export function ConnectServerForm({
  busy,
  policy,
  onConnect,
  onCancel,
}: {
  busy: boolean;
  policy?: McpPolicyDto | null;
  onConnect: (draft: ServerDraft) => Promise<boolean>;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<ServerDraft>(() => ({
    ...EMPTY_SERVER_DRAFT,
    credentialMode: policy?.allowPersonalServers === false ? "tenant_service" : "personal",
  }));
  const set = (patch: Partial<ServerDraft>) => setDraft((d) => ({ ...d, ...patch }));
  const modes =
    policy?.allowPersonalServers === false
      ? CREDENTIAL_MODES.filter((m) => m.value !== "personal")
      : CREDENTIAL_MODES;

  return (
    <form
      className="cmodal"
      aria-label="Connect custom MCP server"
      onSubmit={(event) => {
        event.preventDefault();
        void onConnect(draft).then((ok) => {
          if (ok) setDraft(EMPTY_SERVER_DRAFT);
        });
      }}
    >
      <p className="tl-note">
        Add any Streamable HTTP MCP server. After connecting, RantAI will automatically detect OAuth
        sign-in or let you paste a token.
      </p>
      <div className="cmodal__grid2">
        <label className="cmodal__field">
          <span>Name</span>
          <input
            className="cmodal__input"
            value={draft.name}
            placeholder="Internal CRM"
            onChange={(e) => set({ name: e.target.value })}
          />
        </label>
        <label className="cmodal__field">
          <span>Endpoint URL</span>
          <input
            className="cmodal__input rai-mono"
            value={draft.endpointUrl}
            placeholder="https://mcp.example.com/mcp"
            onChange={(e) => set({ endpointUrl: e.target.value })}
          />
        </label>
      </div>
      <details className="tl-play__schema">
        <summary>Advanced options (credentials mode &amp; manual tool)</summary>
        <div className="cmodal__grid2 tl-adv-form">
          <div className="cmodal__field">
            <span>Credentials</span>
            <SelectMenu
              ariaLabel="Credentials"
              value={draft.credentialMode}
              options={modes}
              onChange={(credentialMode) => set({ credentialMode })}
            />
          </div>
          <label className="cmodal__field">
            <span>Tool name (optional)</span>
            <input
              className="cmodal__input rai-mono"
              value={draft.toolName}
              placeholder="search_issues"
              onChange={(e) => set({ toolName: e.target.value })}
            />
          </label>
        </div>
        <label className="cmodal__field">
          <span>Tool description (optional)</span>
          <input
            className="cmodal__input"
            value={draft.toolDescription}
            onChange={(e) => set({ toolDescription: e.target.value })}
          />
        </label>
      </details>
      <div className="cmodal__actions">
        <Button size="sm" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          size="sm"
          variant="primary"
          type="submit"
          disabled={busy || serverRequest(draft) === null}
        >
          Connect
        </Button>
      </div>
    </form>
  );
}
