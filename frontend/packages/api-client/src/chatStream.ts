// Typed chat-run events decoded from the server's canonical SSE frames
// (`id: {run_id}:{seq}` on data frames, no id on `done`).

import type { components } from "@rantai/contracts";
import type { SseFrame } from "./sse";

type ChatCitation = components["schemas"]["ChatCitationDto"];
type ImageProposal = components["schemas"]["ImageProposalDto"];

export interface McpApprovalRequest {
  serverId: string;
  serverName?: string;
  toolName: string;
  toolSchemaSha256: string;
  resourceVersion: number;
  invocationId?: string;
  securityRevision?: number;
  args: Record<string, unknown>;
}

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
      approvalRequest?: McpApprovalRequest;
      /** The proposal card a `generate_image` call produced; nothing is generated until approved. */
      imageProposal?: ImageProposal;
    }
  | { type: "heartbeat"; id: string | null }
  /** Which agent answers this turn and why (`decided`, `sticky`, `fallback`, `tie`, `named`). */
  | {
      type: "route";
      id: string | null;
      agentId: string;
      agentName: string;
      step: string;
      alternateAgentId: string | null;
    }
  /** A guardrail withdrew the whole answer (`slot` 0 is the answer; ties add slot 1). */
  | { type: "retract"; id: string | null; reasonCode: string; slot: number }
  /** A guardrail masked `[start, end)` (UTF-16 offsets into the answer text) as `[label]`. */
  | { type: "redact"; id: string | null; start: number; end: number; label: string; slot: number }
  /** The ids are those of the stored messages; agent previews store none. */
  | ({ type: "done"; id: string | null; model?: string } & StoredTurnIds)
  /** The model reached its output limit; the text so far is kept as a partial answer. */
  | ({ type: "truncated"; id: string | null } & StoredTurnIds)
  /** The person stopped the run, here or on another device. */
  | ({ type: "cancelled"; id: string | null } & StoredTurnIds)
  | { type: "failed"; id: string | null; reason: string };

/** `failed.reason` when the run ended well but its frames are gone: read the stored chat instead. */
export const REPLAY_LOST = "replay_lost";

export interface StoredTurnIds {
  userMessageId: string | null;
  /** Null when the turn ended before any answer text existed. */
  assistantMessageId: string | null;
}

export interface ChatStreamResult {
  /** From the `x-run-id` response header; needed to resume with `resumeChatStream`. */
  runId: string | null;
  /** Last `id:` seen; send it back as `Last-Event-ID` to resume after a disconnect. */
  lastEventId: string | null;
  outcome: "done" | "truncated" | "cancelled" | "failed" | "incomplete";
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

function slotOf(value: unknown): number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 ? value : 0;
}

function storedIds(data: Record<string, unknown>): StoredTurnIds {
  return {
    userMessageId: str(data.user_message_id) || null,
    assistantMessageId: str(data.assistant_message_id) || null,
  };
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

const PROPOSAL_STRINGS = [
  "proposalId",
  "quoteId",
  "quoteExpiresAt",
  "prompt",
  "purpose",
  "aspectRatio",
  "model",
  "status",
] as const;

/** A proposal card is only shown whole: a frame missing any priced field carries none. */
function parseImageProposal(raw: unknown): ImageProposal | undefined {
  if (typeof raw !== "object" || raw === null) return undefined;
  const row = raw as Record<string, unknown>;
  if (PROPOSAL_STRINGS.some((key) => typeof row[key] !== "string")) return undefined;
  if (typeof row.maxCredits !== "number") return undefined;
  if (typeof row.settings !== "object" || row.settings === null) return undefined;
  return {
    ...(row as unknown as ImageProposal),
    placement: typeof row.placement === "string" ? row.placement : null,
  };
}

function parseApprovalRequest(raw: unknown): McpApprovalRequest | undefined {
  if (typeof raw !== "object" || raw === null) return undefined;
  const row = raw as Record<string, unknown>;
  if (
    typeof row.serverId !== "string" ||
    typeof row.toolName !== "string" ||
    typeof row.toolSchemaSha256 !== "string"
  ) {
    return undefined;
  }
  const args =
    typeof row.args === "object" && row.args !== null && !Array.isArray(row.args)
      ? (row.args as Record<string, unknown>)
      : {};
  return {
    serverId: row.serverId,
    ...(typeof row.serverName === "string" ? { serverName: row.serverName } : {}),
    toolName: row.toolName,
    toolSchemaSha256: row.toolSchemaSha256,
    resourceVersion: typeof row.resourceVersion === "number" ? row.resourceVersion : 1,
    ...(typeof row.invocationId === "string" && row.invocationId.length > 0
      ? { invocationId: row.invocationId }
      : {}),
    ...(typeof row.securityRevision === "number" ? { securityRevision: row.securityRevision } : {}),
    args,
  };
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
    case "tool_result": {
      const approvalRequest = parseApprovalRequest(data.approval_request);
      const imageProposal = parseImageProposal(data.imageProposal);
      return {
        type: "tool_result",
        id,
        callId: str(data.call_id),
        ...(typeof data.name === "string" ? { name: data.name } : {}),
        ...(typeof data.summary === "string" ? { summary: data.summary } : {}),
        ...(typeof data.ok === "boolean" ? { ok: data.ok } : {}),
        ...(typeof data.elapsed_ms === "number" ? { elapsedMs: data.elapsed_ms } : {}),
        ...(approvalRequest ? { approvalRequest } : {}),
        ...(imageProposal ? { imageProposal } : {}),
      };
    }
    case "heartbeat":
      return { type: "heartbeat", id };
    case "route":
      if (typeof data.agent_id !== "string" || data.agent_id === "") return null;
      return {
        type: "route",
        id,
        agentId: data.agent_id,
        agentName: str(data.agent_name),
        step: str(data.step),
        alternateAgentId:
          typeof data.alternate_agent_id === "string" ? data.alternate_agent_id : null,
      };
    case "retract":
      return { type: "retract", id, reasonCode: str(data.reason_code), slot: slotOf(data.slot) };
    case "redact": {
      const start = data.start;
      const end = data.end;
      // A malformed span is dropped rather than guessed: masking the wrong text would be worse.
      if (typeof start !== "number" || typeof end !== "number" || start < 0 || end <= start) {
        return null;
      }
      return { type: "redact", id, start, end, label: str(data.label), slot: slotOf(data.slot) };
    }
    case "done": {
      const model =
        typeof data.model === "string" && data.model.length > 0 ? data.model : undefined;
      return { type: "done", id, ...storedIds(data), ...(model ? { model } : {}) };
    }
    case "truncated":
      return { type: "truncated", id, ...storedIds(data) };
    case "cancelled":
      return { type: "cancelled", id, ...storedIds(data) };
    case "failed":
      return { type: "failed", id, reason: str(data.reason) };
    default:
      return null;
  }
}
