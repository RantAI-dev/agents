import type { McpApprovalRequest } from "@rantai/api-client";
import { Badge, Button, Icon, cx } from "@rantai/ui";
import { useState } from "react";
import "./approvalCard.css";

export interface ApprovalRequestCardProps {
  request: McpApprovalRequest;
  disabled?: boolean;
  /** Mints single-use approval on the server and resumes the agent turn. */
  onApprove: (req: McpApprovalRequest) => Promise<void>;
}

/**
 * Interactive single-use approval card emitted when an MCP tool has `approvalPolicy: "ask"`.
 * Never auto-approves; requires an explicit click to mint a JCS-pinned single-use approval.
 */
export function ApprovalRequestCard({
  request,
  disabled = false,
  onApprove,
}: ApprovalRequestCardProps) {
  const [state, setState] = useState<"pending" | "approving" | "approved" | "denied">("pending");
  const [error, setError] = useState<string | null>(null);

  const approve = async () => {
    setState("approving");
    setError(null);
    try {
      await onApprove(request);
      setState("approved");
    } catch {
      setState("pending");
      setError("Couldn't approve this action. Try again.");
    }
  };

  const formattedArgs = JSON.stringify(request.args ?? {}, null, 2);

  return (
    <section
      className={cx(
        "mcp-appr",
        state === "approved" && "is-approved",
        state === "denied" && "is-denied",
      )}
      aria-label={`Approval required for ${request.toolName}`}
    >
      <div className="mcp-appr__head">
        <Icon name="lock" size={14} />
        <span className="mcp-appr__tool">{request.toolName}</span>
        {request.serverName ? (
          <span className="mcp-appr__server">· {request.serverName}</span>
        ) : null}
        <Badge
          tone={state === "approved" ? "success" : state === "denied" ? "neutral" : "warning"}
          dot
        >
          {state === "approved"
            ? "Approved"
            : state === "denied"
              ? "Denied"
              : state === "approving"
                ? "Approving…"
                : "Approval required"}
        </Badge>
      </div>
      <pre className="mcp-appr__args">{formattedArgs}</pre>
      {error ? (
        <p className="mcp-appr__error" role="alert">
          {error}
        </p>
      ) : null}
      {state === "pending" || state === "approving" ? (
        <div className="mcp-appr__actions">
          <span className="mcp-appr__hint">
            Single-use approval pinned to these exact arguments.
          </span>
          <div className="mcp-appr__btns">
            <Button
              size="sm"
              variant="ghost"
              disabled={disabled || state === "approving"}
              onClick={() => setState("denied")}
            >
              Deny
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={disabled || state === "approving"}
              onClick={() => void approve()}
            >
              {state === "approving" ? "Approving…" : "Approve & Run"}
            </Button>
          </div>
        </div>
      ) : null}
    </section>
  );
}
