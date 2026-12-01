import type { McpPreviewResponse, McpServerDto, McpToolDto } from "@rantai/api-client";
import { Badge, Button, Icon, Modal, SelectMenu, Switch } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { SchemaDiffView } from "./SchemaDiffView";
import { SchemaForm } from "./SchemaForm";
import { humanizeEnum, isToolDrifted, parseArgs, shortPin } from "./tools";

const CAPABILITY_OPTIONS = [
  { value: "unknown", label: "Unreviewed (requires approval)" },
  { value: "read_only", label: "Read-only (exempt from write floor)" },
  { value: "write", label: "Write (requires approval)" },
  { value: "destructive", label: "Destructive (requires approval)" },
] as const;

export interface McpToolPlaygroundModalProps {
  api: RantaiApi;
  server: McpServerDto;
  tool: McpToolDto;
  onClose: () => void;
  onToolUpdated: (tool: McpToolDto) => void;
}

/** Per-tool inspector: real schema diff, server-pinned params, and schema-driven Tool Playground. */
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

  const drifted = isToolDrifted(tool);
  const observedSchema = tool.observedInputSchema ?? tool.inputSchema;
  const annotationsObj =
    tool.annotations && typeof tool.annotations === "object" && !Array.isArray(tool.annotations)
      ? (tool.annotations as Record<string, unknown>)
      : null;
  const annotationEntries = annotationsObj ? Object.entries(annotationsObj) : [];

  const updateClassification = async (capabilityClassification: string) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await api.updateMcpTool(server.id, tool.id, { capabilityClassification });
      onToolUpdated(updated);
      setNotice(`Capability classification set to ${humanizeEnum(capabilityClassification)}.`);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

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
      <div className="tl-form">
        <div className="tl-divider-section">
          <div className="tl-section__head">
            <h3 className="tl-subhead">Schema pin</h3>
            <Badge
              tone={tool.catalogState === "removed" ? "danger" : drifted ? "warning" : "success"}
              dot
            >
              {tool.catalogState === "removed"
                ? "Removed upstream"
                : drifted
                  ? "Schema drift"
                  : "Pinned"}
            </Badge>
          </div>
          <p className="tl-card__sub rai-mono">
            Approved {shortPin(tool.approvedSchemaSha256)} · Observed{" "}
            {shortPin(tool.observedSchemaSha256)}
          </p>
          {drifted ? (
            <>
              <div className="tl-banner tl-banner--warn">
                <span>
                  Upstream schema changed since approval. Execution is blocked until an admin
                  approves the update.
                </span>
                {server.canManageAccess ? (
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={busy}
                    onClick={() => void approveSchema()}
                  >
                    Approve schema update
                  </Button>
                ) : null}
              </div>
              <SchemaDiffView approvedSchema={tool.inputSchema} observedSchema={observedSchema} />
            </>
          ) : null}
          <details className="tl-disclosure">
            <summary>Approved input JSON schema</summary>
            <div className="tl-disclosure__body">
              <pre className="tl-pre rai-mono">
                {JSON.stringify(tool.inputSchema ?? {}, null, 2)}
              </pre>
            </div>
          </details>
        </div>

        <div className="tl-divider-section">
          <div className="tl-section__head">
            <h3 className="tl-subhead">Capability classification</h3>
            <Badge tone={tool.capabilityClassification === "read_only" ? "neutral" : "warning"} dot>
              {humanizeEnum(tool.capabilityClassification ?? "unknown")}
            </Badge>
          </div>
          <p className="tl-note">
            Workspace write-floor protection requires human approval for every tool except those
            explicitly classified as Read-only by an admin.
          </p>
          {server.canManageAccess ? (
            <SelectMenu
              ariaLabel={`Capability classification for ${tool.toolName}`}
              value={tool.capabilityClassification ?? "unknown"}
              options={CAPABILITY_OPTIONS}
              onChange={(val) => void updateClassification(val)}
            />
          ) : null}
          {annotationEntries.length > 0 ? (
            <details className="tl-disclosure">
              <summary>Upstream MCP annotations (untrusted hint)</summary>
              <div className="tl-disclosure__body">
                <dl className="tl-kv">
                  {annotationEntries.map(([k, v]) => (
                    <div key={k} style={{ display: "contents" }}>
                      <dt>{k}</dt>
                      <dd>{String(v)}</dd>
                    </div>
                  ))}
                </dl>
              </div>
            </details>
          ) : null}
        </div>

        <div className="tl-divider-section">
          <div className="tl-section__head">
            <h3 className="tl-subhead">Server-pinned parameters</h3>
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
            className="cmodal__input rai-mono tl-json-area"
            rows={3}
            spellCheck={false}
            aria-label="Pinned parameters JSON"
            readOnly={!server.canEdit}
            value={pinnedText}
            onChange={(e) => setPinnedText(e.target.value)}
          />
          {!pinnedIsObject ? (
            <p className="tl-error" role="alert">
              Pinned parameters must be a JSON object.
            </p>
          ) : null}
        </div>

        <div className="tl-divider-section">
          <div className="tl-section__head">
            <h3 className="tl-subhead">Tool Playground</h3>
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
          {executeLive ? (
            <p className="tl-banner tl-banner--warn" role="alert">
              Live execution sends a real request to {server.name} using your active credentials and
              may modify external data.
            </p>
          ) : null}
          <SchemaForm
            schema={tool.inputSchema}
            valueText={argsText}
            onChangeText={setArgsText}
            label="Test arguments"
            readOnly={busy}
          />
          <div className="tl-form__actions">
            <Button
              size="sm"
              variant={executeLive ? "danger" : "primary"}
              disabled={busy || !parsedArgs.ok}
              icon={<Icon name="zap" size={14} />}
              onClick={() => void runPreview()}
            >
              {busy ? "Running…" : executeLive ? "Execute live" : "Dry-run preview"}
            </Button>
          </div>
        </div>

        {notice ? (
          <output className="tl-ok" aria-live="polite">
            {notice}
          </output>
        ) : null}
        {error ? (
          <p className="tl-error" role="alert">
            {error}
          </p>
        ) : null}

        {preview ? (
          <div className="tl-divider-section">
            <div className="tl-section__head">
              <Badge
                tone={
                  preview.status === "executed" || preview.status === "ready" || preview.valid
                    ? "success"
                    : "danger"
                }
                dot
              >
                {preview.status
                  ? humanizeEnum(preview.status)
                  : preview.valid
                    ? "Valid"
                    : "Rejected"}
              </Badge>
              <span className="tl-note">
                {preview.approvalRequired ? "Approval required" : "No approval required"} ·{" "}
                {humanizeEnum(preview.effectiveCredentialMode)}
              </span>
            </div>
            {preview.error ? (
              <p className="tl-error" role="alert">
                {preview.error}
              </p>
            ) : null}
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
