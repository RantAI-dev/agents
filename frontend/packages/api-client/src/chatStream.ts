// Typed chat-run events decoded from the server's canonical SSE frames
// (`id: {run_id}:{seq}` on data frames, no id on `done`).

import type { components } from "@rantai/contracts";
import type { SseFrame } from "./sse";

type ChatCitation = components["schemas"]["ChatCitationDto"];

export type ChatStreamEvent =
  | { type: "start"; id: string | null }
  | { type: "delta"; id: string | null; text: string }
  | { type: "citations"; id: string | null; citations: ChatCitation[] }
  | { type: "tool_call"; id: string | null; callId: string; name: string }
  | {
      type: "tool_result";
      id: string | null;
      callId: string;
      name?: string;
      summary?: string;
      ok?: boolean;
      elapsedMs?: number;
    }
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

function parseCitations(raw: unknown): ChatCitation[] {
  if (!Array.isArray(raw)) return [];
  const out: ChatCitation[] = [];
  for (const item of raw) {
    if (typeof item !== "object" || item === null) continue;
    const row = item as Record<string, unknown>;
    if (typeof row.docId !== "string" || typeof row.title !== "string") continue;
    out.push({
      index: typeof row.index === "number" ? row.index : out.length + 1,
      docId: row.docId,
      kbId: str(row.kbId),
      title: row.title,
      filename: str(row.filename),
      snippet: str(row.snippet),
      page: typeof row.page === "number" ? row.page : 1,
      score: typeof row.score === "number" ? row.score : 0,
    });
  }
  return out;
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
    case "citations":
      return { type: "citations", id, citations: parseCitations(data.citations) };
    case "tool_call":
      return { type: "tool_call", id, callId: str(data.call_id), name: str(data.name) };
    case "tool_result":
      return {
        type: "tool_result",
        id,
        callId: str(data.call_id),
        ...(typeof data.name === "string" ? { name: data.name } : {}),
        ...(typeof data.summary === "string" ? { summary: data.summary } : {}),
        ...(typeof data.ok === "boolean" ? { ok: data.ok } : {}),
        ...(typeof data.elapsed_ms === "number" ? { elapsedMs: data.elapsed_ms } : {}),
      };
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
