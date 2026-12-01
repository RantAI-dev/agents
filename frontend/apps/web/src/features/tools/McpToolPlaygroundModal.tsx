import type { McpPreviewResponse, McpServerDto, McpToolDto } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, Switch } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { parseArgs, shortPin } from "./tools";

export interface McpToolPlaygroundModalProps {
  api: RantaiApi;
  server: McpServerDto;
  tool: McpToolDto;
  onClose: () => void;
  onToolUpdated: (tool: McpToolDto) => void;
}

/** Per-tool modal: schema drift review, server-pinned parameter editor, and Tool Playground. */
export function McpToolPlaygroundModal({
  api,
  server,
  tool,
  onClose,
  onToolUpdated,
}: McpToolPlaygroundModalProps) {
  const [pinnedText, setPinnedText] = useState(() =>
    JSON.stringify(tool.pinnedParams ?? {}, null, 2),
  );
  const [argsText, setArgsText] = useState("{}");
  const [executeLive, setExecuteLive] = useState(false);
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<McpPreviewResponse | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const parsedPinned = parseArgs(pinnedText);
  const pinnedIsObject =
    parsedPinned.ok &&
    typeof parsedPinned.value === "object" &&
    parsedPinned.value !== null &&
    !Array.isArray(parsedPinned.value);
  const parsedArgs = parseArgs(argsText);

  const isDrifted =
    tool.catalogState === "drift" || tool.approvedSchemaSha256 !== tool.observedSchemaSha256;

  const savePinned = async () => {
    if (!pinnedIsObject || !parsedPinned.ok) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.updateMcpTool(server.id, tool.id, {
        pinnedParams: parsedPinned.value as Record<string, unknown>,
      });
      onToolUpdated(updated);
      setNotice("Pinned parameters saved.");
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const approveSchema = async () => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.updateMcpTool(server.id, tool.id, {
        approveObservedSchema: true,
      });
      onToolUpdated(updated);
      setNotice("Observed schema approved and re-pinned.");
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  const runPreview = async () => {
    if (!parsedArgs.ok) return;
    setBusy(true);
    setError(null);
    setPreview(null);
    try {
      const res = await api.previewMcpTool(server.id, tool.id, {
        args: parsedArgs.value,
        execute: executeLive,
      });
      setPreview(res);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Modal open onClose={onClose} title={`${server.name} · ${tool.toolName}`}>
      <div className="tl-play">
        <div className="tl-play__block">
          <div className="tl-play__head">
            <span className="tl-eyebrow">Schema pin</span>
            <Badge
              tone={tool.catalogState === "removed" ? "danger" : isDrifted ? "warning" : "success"}
              dot
            >
              {tool.catalogState === "removed"
                ? "Removed upstream"
                : isDrifted
                  ? "Schema drift"
                  : "Pinned"}
            </Badge>
          </div>
          <div className="tl-play__hashes rai-mono">
            <span>Approved: {shortPin(tool.approvedSchemaSha256)}</span>
            <span>Observed: {shortPin(tool.observedSchemaSha256)}</span>
          </div>
          {isDrifted ? (
            <div className="tl-play__drift">
              <p className="tl-note">
                This tool&apos;s upstream input schema changed since it was last approved. Execution
                is blocked until an admin reviews and approves the new schema.
              </p>
              {server.canManageAccess ? (
                <Button
                  size="sm"
                  variant="primary"
                  disabled={busy}
                  onClick={() => void approveSchema()}
                >
                  Approve observed schema
                </Button>
              ) : null}
            </div>
          ) : null}
          <details className="tl-play__schema">
            <summary>Input JSON schema</summary>
            <pre className="tl-pre rai-mono">{JSON.stringify(tool.inputSchema ?? {}, null, 2)}</pre>
          </details>
        </div>

        <div className="tl-play__block">
          <div className="tl-play__head">
            <span className="tl-eyebrow">Server-pinned parameters</span>
            {server.canEdit ? (
              <Button
                size="sm"
                variant="secondary"
                disabled={busy || !pinnedIsObject}
                onClick={() => void savePinned()}
              >
                Save pins
              </Button>
            ) : null}
          </div>
          <textarea
            className="field__area rai-mono"
            rows={3}
            aria-label="Pinned parameters JSON"
            readOnly={!server.canEdit}
            value={pinnedText}
            onChange={(e) => setPinnedText(e.target.value)}
          />
          {!pinnedIsObject ? (
            <p className="tl-error">Pinned parameters must be a JSON object.</p>
          ) : null}
        </div>

        <div className="tl-play__block">
          <div className="tl-play__head">
            <span className="tl-eyebrow">Tool Playground</span>
            <span className="tl-pin__switch">
              <span className="tl-pin__label">Execute live call</span>
              <Switch
                checked={executeLive}
                disabled={busy}
                label="Execute live call"
                onCheckedChange={setExecuteLive}
              />
            </span>
          </div>
          <textarea
            className="field__area rai-mono"
            rows={4}
            aria-label="Test arguments JSON"
            value={argsText}
            onChange={(e) => setArgsText(e.target.value)}
          />
          {!parsedArgs.ok ? <p className="tl-error">Arguments must be valid JSON.</p> : null}
          <div className="tl-form__actions">
            <Button
              size="sm"
              variant="primary"
              disabled={busy || !parsedArgs.ok}
              icon={<Icon name="zap" size={14} />}
              onClick={() => void runPreview()}
            >
              {busy ? "Running…" : executeLive ? "Execute live" : "Dry-run preview"}
            </Button>
          </div>
        </div>

        {notice ? <p className="tl-ok">{notice}</p> : null}
        {error ? (
          <p className="tl-error" role="alert">
            {error}
          </p>
        ) : null}

        {preview ? (
          <div className="tl-play__out">
            <div className="tl-play__head">
              <Badge tone={preview.valid ? "success" : "danger"} dot>
                {preview.valid ? "Valid" : "Rejected"}
              </Badge>
              <span className="tl-conn__meta">
                {preview.approvalRequired ? "Approval required" : "No approval required"} ·{" "}
                {preview.effectiveCredentialMode}
              </span>
            </div>
            {preview.error ? <p className="tl-error">{preview.error}</p> : null}
            <pre className="tl-pre rai-mono">
              {JSON.stringify(
                preview.executed ? (preview.output ?? preview.preparedArgs) : preview.preparedArgs,
                null,
                2,
              )}
            </pre>
          </div>
        ) : null}
      </div>
    </Modal>
  );
}
