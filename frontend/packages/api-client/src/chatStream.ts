// Typed chat-run events decoded from the server's canonical SSE frames
// (`id: {run_id}:{seq}` on data frames, no id on `done`).

import type { SseFrame } from "./sse";

export type ChatStreamEvent =
  | { type: "start"; id: string | null }
  | { type: "delta"; id: string | null; text: string }
  | { type: "tool_call"; id: string | null; callId: string; name: string }
  | { type: "tool_result"; id: string | null; callId: string }
  | { type: "heartbeat"; id: string | null }
  | { type: "done"; id: string | null }
  | { type: "failed"; id: string | null; reason: string };

export interface ChatStreamResult {
  /** From the `x-run-id` response header; needed to resume with `resumeChatStream`. */
  runId: string | null;
  /** Last `id:` seen; send it back as `Last-Event-ID` to resume after a disconnect. */
  lastEventId: string | null;
  outcome: "done" | "failed" | "incomplete";
}

function parseData(data: string): Record<string, unknown> {
  try {
    const value: unknown = JSON.parse(data);
    return typeof value === "object" && value !== null ? (value as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

function str(value: unknown): string {
  return typeof value === "string" ? value : "";
}

/** Unknown event names decode to null so newer servers never break older clients. */
export function decodeChatFrame(frame: SseFrame): ChatStreamEvent | null {
  const data = parseData(frame.data);
  const id = frame.id;
  switch (frame.event) {
    case "start":
      return { type: "start", id };
    case "delta":
      return { type: "delta", id, text: str(data.text) };
    case "tool_call":
      return { type: "tool_call", id, callId: str(data.call_id), name: str(data.name) };
    case "tool_result":
      return { type: "tool_result", id, callId: str(data.call_id) };
    case "heartbeat":
      return { type: "heartbeat", id };
    case "done":
      return { type: "done", id };
    case "failed":
      return { type: "failed", id, reason: str(data.reason) };
    default:
      return null;
  }
}
