import type { McpPolicyDto } from "@rantai/api-client";
import { Button, SelectMenu } from "@rantai/ui";
import { useState } from "react";
import { CREDENTIAL_MODES, EMPTY_SERVER_DRAFT, type ServerDraft, serverRequest } from "./tools";

function validateDraft(draft: ServerDraft): string | null {
  if (!draft.name.trim()) return "Enter a server name.";
  const raw = draft.endpointUrl.trim();
  if (!raw) return "Enter an HTTPS Streamable HTTP endpoint URL.";
  try {
    const parsed = new URL(raw);
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
      return "Endpoint URL must start with https:// or http://.";
    }
  } catch {
    return "Enter a valid URL (for example, https://mcp.example.com/mcp).";
  }
  return null;
}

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
  const [attempted, setAttempted] = useState(false);
  const set = (patch: Partial<ServerDraft>) => setDraft((d) => ({ ...d, ...patch }));
  const modes =
    policy?.allowPersonalServers === false
      ? CREDENTIAL_MODES.filter((m) => m.value !== "personal")
      : CREDENTIAL_MODES;
  const validationError = validateDraft(draft);

  return (
    <form
      className="cmodal"
      aria-label="Connect custom MCP server"
      noValidate
      onSubmit={(event) => {
        event.preventDefault();
        setAttempted(true);
        if (serverRequest(draft) === null) return;
        void onConnect(draft).then((ok) => {
          if (ok) {
            setDraft(EMPTY_SERVER_DRAFT);
            setAttempted(false);
          }
        });
      }}
    >
      <p className="tl-note">
        Add any Streamable HTTP MCP server. After connecting, RantAI opens the server workspace to
        complete OAuth sign-in or token setup.
      </p>
      <div className="cmodal__grid2">
        <label className="cmodal__field">
          <span>Name</span>
          <input
            className="cmodal__input"
            value={draft.name}
            placeholder="Internal CRM"
            autoComplete="off"
            onChange={(e) => set({ name: e.target.value })}
          />
        </label>
        <label className="cmodal__field">
          <span>Endpoint URL</span>
          <input
            className="cmodal__input rai-mono"
            type="url"
            spellCheck={false}
            autoComplete="off"
            value={draft.endpointUrl}
            placeholder="https://mcp.example.com/mcp"
            onChange={(e) => set({ endpointUrl: e.target.value })}
          />
        </label>
      </div>
      {attempted && validationError ? (
        <p className="tl-error" role="alert">
          {validationError}
        </p>
      ) : null}
      <details className="tl-disclosure">
        <summary>Advanced options (credentials mode &amp; manual tool)</summary>
        <div className="tl-disclosure__body">
          <div className="cmodal__grid2">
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
                spellCheck={false}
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
        </div>
      </details>
      <div className="cmodal__actions">
        <Button size="sm" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button size="sm" variant="primary" type="submit" disabled={busy}>
          {busy ? "Connecting…" : "Connect"}
        </Button>
      </div>
    </form>
  );
}
