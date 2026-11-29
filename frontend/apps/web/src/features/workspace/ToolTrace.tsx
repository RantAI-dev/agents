import { Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { type ToolCallTrace, formatMs, toolLabel, traceSummary } from "./toolCalls";
import "./chatUx.css";

const STATUS_LABEL: Record<ToolCallTrace["status"], string> = {
  running: "Running",
  ok: "Done",
  error: "Failed",
  stopped: "No result",
};

/**
 * The agent's tool steps for one answer, folded into a calm pill above it: what it searched,
 * read and queried, each step's outcome and how long it took.
 */
export function ToolTrace({
  calls,
  defaultOpen = false,
}: {
  calls: readonly ToolCallTrace[];
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  if (calls.length === 0) return null;
  const running = calls.find((c) => c.status === "running");
  const failed = calls.filter((c) => c.status === "error").length;
  return (
    <div className={cx("tool-trace", open && "is-open", running && "is-running")}>
      <button
        type="button"
        className="tool-trace__pill"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
      >
        <span className="tool-trace__beacon" aria-hidden="true" />
        <span className="tool-trace__label">
          {running ? `${toolLabel(running.name)}…` : traceSummary(calls)}
        </span>
        {failed > 0 && !running ? (
          <span className="tool-trace__failed">{failed} failed</span>
        ) : null}
        <Icon name="chevron-down" size={13} className="tool-trace__chev" />
      </button>
      {open ? (
        <ol className="tool-trace__steps" aria-label="Tool steps">
          {calls.map((c) => (
            <li key={c.callId} className={cx("tool-step", `tool-step--${c.status}`)}>
              <span className="tool-step__mark" aria-hidden="true">
                {c.status === "ok" ? <Icon name="check" size={11} /> : null}
                {c.status === "error" ? <Icon name="x" size={11} /> : null}
              </span>
              <div className="tool-step__body">
                <div className="tool-step__line">
                  <span className="tool-step__name">{toolLabel(c.name)}</span>
                  <span className="tool-step__status">{STATUS_LABEL[c.status]}</span>
                  {typeof c.elapsedMs === "number" ? (
                    <span className="tool-step__ms rai-mono">{formatMs(c.elapsedMs)}</span>
                  ) : null}
                </div>
                {c.summary ? <p className="tool-step__summary">{c.summary}</p> : null}
              </div>
            </li>
          ))}
        </ol>
      ) : null}
    </div>
  );
}
