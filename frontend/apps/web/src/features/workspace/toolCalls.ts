import type { ChatStreamEvent, ImageProposalDto, McpApprovalRequest } from "@rantai/api-client";

/** One tool step of an agent turn, built from `tool_call` then `tool_result`. */
export interface ToolCallTrace {
  callId: string;
  name: string;
  /** `stopped`: the turn ended before this call reported back. */
  status: "running" | "ok" | "error" | "stopped";
  summary?: string;
  elapsedMs?: number;
  approvalRequest?: McpApprovalRequest;
  imageProposal?: ImageProposalDto;
}

const TOOL_LABELS: Record<string, string> = {
  kb_search: "Search knowledge",
  kb_outline: "Inspect outline",
  kb_read: "Read passage",
  kb_query_table: "Query table",
  kb_list_documents: "List documents",
  recall_memory: "Recalled memory",
  // Stored only when the answer completes, so the step does not claim that it is done.
  memory_save: "Update memory",
  memory_forget: "Forget memory",
  search_past_chats: "Searched past chats",
};

export function toolLabel(name: string): string {
  const known = TOOL_LABELS[name];
  if (known) return known;
  const words = name.replace(/[_.-]+/g, " ").trim();
  return words ? `${words[0]?.toUpperCase()}${words.slice(1)}` : "Tool";
}

/**
 * Folds one stream event into the call list; anything other than a tool event returns the same
 * array. A result whose call never arrived (resumed stream) still lands as its own step.
 */
export function applyToolEvent(
  calls: readonly ToolCallTrace[],
  event: ChatStreamEvent,
): readonly ToolCallTrace[] {
  if (event.type === "tool_call") {
    if (calls.some((c) => c.callId === event.callId)) return calls;
    return [...calls, { callId: event.callId, name: event.name, status: "running" }];
  }
  if (event.type !== "tool_result") return calls;
  const settle = (c: ToolCallTrace): ToolCallTrace => ({
    ...c,
    name: event.name || c.name,
    status: event.ok === false ? "error" : "ok",
    ...(event.summary !== undefined ? { summary: event.summary } : {}),
    ...(event.elapsedMs !== undefined ? { elapsedMs: event.elapsedMs } : {}),
    ...(event.approvalRequest !== undefined ? { approvalRequest: event.approvalRequest } : {}),
    ...(event.imageProposal !== undefined ? { imageProposal: event.imageProposal } : {}),
  });
  if (!calls.some((c) => c.callId === event.callId)) {
    return [...calls, settle({ callId: event.callId, name: event.name ?? "", status: "running" })];
  }
  return calls.map((c) => (c.callId === event.callId ? settle(c) : c));
}

/** A turn that ended (done, failed or stopped) leaves no step spinning. */
export function settleToolCalls(calls: readonly ToolCallTrace[]): readonly ToolCallTrace[] {
  return calls.some((c) => c.status === "running")
    ? calls.map((c) => (c.status === "running" ? { ...c, status: "stopped" } : c))
    : calls;
}

export function formatMs(ms: number): string {
  return ms >= 1000 ? `${(ms / 1000).toFixed(ms >= 10_000 ? 0 : 1)}s` : `${Math.round(ms)}ms`;
}

/** `Knowledge tools · 3 calls · 420ms`; non-KB tools read as plain `Tools`. */
export function traceSummary(calls: readonly ToolCallTrace[]): string {
  const kbOnly = calls.length > 0 && calls.every((c) => c.name.startsWith("kb_"));
  const parts = [
    kbOnly ? "Knowledge tools" : "Tools",
    `${calls.length} ${calls.length === 1 ? "call" : "calls"}`,
  ];
  const timed = calls.filter((c) => typeof c.elapsedMs === "number");
  if (timed.length > 0) parts.push(formatMs(timed.reduce((t, c) => t + (c.elapsedMs ?? 0), 0)));
  return parts.join(" · ");
}
