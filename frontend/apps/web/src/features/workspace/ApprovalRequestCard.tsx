import type { McpApprovalRequest, McpInvocationDto } from "@rantai/api-client";
import { Badge, Button, Icon, cx } from "@rantai/ui";
import { useMemo, useState } from "react";
import { failureOf } from "../../lib/resource";
import "./approvalCard.css";

export interface ApprovalRequestCardProps {
  request: McpApprovalRequest;
  disabled?: boolean;
  /** Approves (and directly executes sealed durable invocations) on user click. */
  onApprove: (req: McpApprovalRequest) => Promise<McpInvocationDto | null | undefined>;
  /** Persists denial on the durable request when supported. */
  onDeny?: ((req: McpApprovalRequest) => Promise<void>) | undefined;
}

/**
 * Interactive single-use approval card emitted when an MCP tool requires human consent.
 * Never auto-approves; requires an explicit click to decide and execute the durable invocation.
 */
export function ApprovalRequestCard({
  request,
  disabled = false,
  onApprove,
  onDeny,
}: ApprovalRequestCardProps) {
  const [state, setState] = useState<"pending" | "approving" | "denying" | "approved" | "denied">(
    "pending",
  );
  const [outcome, setOutcome] = useState<McpInvocationDto | null>(null);
  const [error, setError] = useState<string | null>(null);

  const approve = async () => {
    setState("approving");
    setError(null);
    try {
      const executed = await onApprove(request);
      if (executed) setOutcome(executed);
      setState("approved");
    } catch (err) {
      setState("pending");
      setError(failureOf(err).message || "Couldn't approve this action. Try again.");
    }
  };

  const deny = async () => {
    setState("denying");
    setError(null);
    try {
      if (onDeny) await onDeny(request);
      setState("denied");
    } catch (err) {
      setState("pending");
      setError(failureOf(err).message || "Couldn't record denial. Try again.");
    }
  };

  const busy = state === "approving" || state === "denying";
  const formattedArgs = useMemo(() => JSON.stringify(request.args ?? {}, null, 2), [request.args]);
  const failedExec = outcome?.executionState === "failed";
  const executedOutput = useMemo(
    () =>
      outcome?.output !== undefined && outcome.output !== null
        ? typeof outcome.output === "string"
          ? outcome.output
          : JSON.stringify(outcome.output, null, 2)
        : null,
    [outcome?.output],
  );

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
          tone={
            failedExec
              ? "danger"
              : state === "approved"
                ? "success"
                : state === "denied"
                  ? "neutral"
                  : "warning"
          }
          dot
        >
          {failedExec
            ? "Execution failed"
            : state === "approved"
              ? outcome?.executionState === "completed"
                ? "Executed"
                : "Approved"
              : state === "denied"
                ? "Denied"
                : state === "approving"
                  ? "Running…"
                  : state === "denying"
                    ? "Denying…"
                    : "Approval required"}
        </Badge>
      </div>
      <pre className="mcp-appr__args">{formattedArgs}</pre>
      {outcome?.resultSummary ? (
        <p className={failedExec ? "mcp-appr__error" : "mcp-appr__hint"}>{outcome.resultSummary}</p>
      ) : null}
      {executedOutput ? <pre className="mcp-appr__args">{executedOutput}</pre> : null}
      {error ? (
        <p className="mcp-appr__error" role="alert">
          {error}
        </p>
      ) : null}
      {state === "pending" || busy ? (
        <div className="mcp-appr__actions">
          <span className="mcp-appr__hint">
            Single-use approval pinned to these exact sealed arguments.
          </span>
          <div className="mcp-appr__btns">
            <Button
              size="sm"
              variant="ghost"
              disabled={disabled || busy}
              onClick={() => void deny()}
            >
              {state === "denying" ? "Denying…" : "Deny"}
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={disabled || busy}
              onClick={() => void approve()}
            >
              {state === "approving" ? "Running…" : "Approve & Run"}
            </Button>
          </div>
        </div>
      ) : null}
    </section>
  );
}
