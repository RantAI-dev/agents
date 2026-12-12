import type {
  ChatAttachmentDto,
  ChatCitationDto,
  ChatDetailDto,
  ChatSessionDto,
  ChatStreamEvent,
  ChatStreamResult,
  PostMessageRequest,
  ProjectDto,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import { failureOf, settle } from "../../lib/resource";
import { type Retraction, applyRedaction } from "./answerGuard";
import type { RecentChat } from "./data";
import { type ToolCallTrace, applyToolEvent, settleToolCalls } from "./toolCalls";

export interface ThreadMessage {
  id: string;
  role: "user" | "assistant";
  content: string;
  /** `sending` until the server echoes the persisted (redacted) user text back. */
  status: "sending" | "streaming" | "done" | "failed";
  /** Grounded KB citations attached to assistant turns (always empty in Incognito). */
  citations?: readonly ChatCitationDto[];
  /** Files uploaded with a user turn (`POST /v1/files`), rendered above the prompt. */
  attachments?: readonly ChatAttachmentDto[];
  /** Tool steps the agent took for this answer, live while it streams. */
  toolCalls?: readonly ToolCallTrace[];
  /** The agent Auto routed this answer to, from the run's `route` frame. */
  answeredBy?: { agentId: string; agentName: string; step: string };
  /** Set when a guardrail withdrew this answer; its text, sources and steps are already dropped. */
  retracted?: Retraction;
}

export interface ChatThread {
  chatId: string | null;
  incognito: boolean;
  messages: ThreadMessage[];
  streaming: boolean;
  error: string | null;
  /** Resume cursor (`{run_id}:{seq}`) for the latest run. */
  runId: string | null;
  lastEventId: string | null;
}

export interface Turn {
  userId: string;
  assistantId: string;
}

export type ThreadAction =
  | { type: "reset"; incognito: boolean }
  | { type: "load"; thread: ChatThread }
  | {
      type: "user-sent";
      turn: Turn;
      text: string;
      attachments?: readonly ChatAttachmentDto[] | undefined;
    }
  | { type: "chat-created"; turn: Turn; chat: ChatSessionDto }
  | { type: "stream-event"; turn: Turn; event: ChatStreamEvent }
  | { type: "stream-ended"; turn: Turn; result: ChatStreamResult }
  | { type: "turn-failed"; turn: Turn; message: string }
  /** The user pressed Stop: keep whatever streamed so far, with no error banner. */
  | { type: "stopped"; turn: Turn };

export function emptyThread(incognito = false): ChatThread {
  return {
    chatId: null,
    incognito,
    messages: [],
    streaming: false,
    error: null,
    runId: null,
    lastEventId: null,
  };
}

export const STREAM_FAILED = "Agents couldn't finish this response. Try sending it again.";

function patch(
  messages: ThreadMessage[],
  id: string,
  change: (m: ThreadMessage) => ThreadMessage,
): ThreadMessage[] {
  return messages.map((m) => (m.id === id ? change(m) : m));
}

function applyEvent(state: ChatThread, turn: Turn, event: ChatStreamEvent): ChatThread {
  const lastEventId = event.id ?? state.lastEventId;
  switch (event.type) {
    case "delta": {
      const user = state.messages.find((m) => m.id === turn.userId);
      // The run's first delta is the server's persisted copy of the user turn.
      if (user?.status === "sending") {
        return {
          ...state,
          lastEventId,
          messages: patch(state.messages, turn.userId, (m) => ({
            ...m,
            content: event.text,
            status: "done",
          })),
        };
      }
      return {
        ...state,
        lastEventId,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          content: m.content + event.text,
        })),
      };
    }
    case "citations":
      return {
        ...state,
        lastEventId,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          citations: event.citations,
        })),
      };
    case "tool_call":
    case "tool_result":
      return {
        ...state,
        lastEventId,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          toolCalls: applyToolEvent(m.toolCalls ?? [], event),
        })),
      };
    case "route":
      return {
        ...state,
        lastEventId,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          answeredBy: { agentId: event.agentId, agentName: event.agentName, step: event.step },
        })),
      };
    case "retract":
      // Only the main answer exists today; tie answers (slot 1) arrive with the router.
      if (event.slot !== 0) return { ...state, lastEventId };
      return {
        ...state,
        lastEventId,
        messages: patch(state.messages, turn.assistantId, (m) => {
          const { citations: _c, toolCalls: _t, ...rest } = m;
          return { ...rest, content: "", retracted: { reasonCode: event.reasonCode } };
        }),
      };
    case "redact":
      if (event.slot !== 0) return { ...state, lastEventId };
      return {
        ...state,
        lastEventId,
        messages: patch(state.messages, turn.assistantId, (m) =>
          m.retracted
            ? m
            : { ...m, content: applyRedaction(m.content, event.start, event.end, event.label) },
        ),
      };
    case "failed":
      return {
        ...state,
        lastEventId,
        streaming: false,
        error: STREAM_FAILED,
        messages: patch(state.messages, turn.assistantId, (m) =>
          settled({ ...m, status: "failed" }),
        ),
      };
    case "done":
      return finish(state, turn, lastEventId);
    default:
      return { ...state, lastEventId };
  }
}

/** No tool step keeps spinning once its answer has ended. */
function settled(m: ThreadMessage): ThreadMessage {
  return m.toolCalls ? { ...m, toolCalls: settleToolCalls(m.toolCalls) } : m;
}

function finish(state: ChatThread, turn: Turn, lastEventId: string | null): ChatThread {
  return {
    ...state,
    lastEventId,
    streaming: false,
    messages: state.messages.map((m) =>
      m.id === turn.userId || m.id === turn.assistantId
        ? settled({ ...m, status: m.status === "failed" ? "failed" : "done" })
        : m,
    ),
  };
}

/** A turn reports back after the person may have moved on; it only speaks for its own thread. */
function isStale(state: ChatThread, action: ThreadAction): boolean {
  if (action.type === "user-sent" || !("turn" in action)) return false;
  const { userId, assistantId } = action.turn;
  return !state.messages.some((m) => m.id === userId || m.id === assistantId);
}

export function threadReducer(state: ChatThread, action: ThreadAction): ChatThread {
  if (isStale(state, action)) return state;
  switch (action.type) {
    case "reset":
      return emptyThread(action.incognito);
    case "load":
      return action.thread;
    case "user-sent":
      return {
        ...state,
        streaming: true,
        error: null,
        messages: [
          ...state.messages,
          {
            id: action.turn.userId,
            role: "user",
            content: action.text,
            status: "sending",
            ...(action.attachments && action.attachments.length > 0
              ? { attachments: action.attachments }
              : {}),
          },
          { id: action.turn.assistantId, role: "assistant", content: "", status: "streaming" },
        ],
      };
    case "chat-created":
      return { ...state, chatId: action.chat.id, incognito: action.chat.isIncognito };
    case "stream-event":
      return applyEvent(state, action.turn, action.event);
    case "stream-ended": {
      const next = { ...state, runId: action.result.runId ?? state.runId };
      if (action.result.outcome === "incomplete" && state.streaming) {
        return {
          ...next,
          streaming: false,
          error: STREAM_FAILED,
          messages: patch(next.messages, action.turn.assistantId, (m) =>
            settled({ ...m, status: "failed" }),
          ),
        };
      }
      return state.streaming ? finish(next, action.turn, state.lastEventId) : next;
    }
    case "stopped": {
      // A stale or repeated stop (thread reset, turn already settled) must not end a newer turn.
      const answer = state.messages.find((m) => m.id === action.turn.assistantId);
      if (answer?.status !== "streaming") return state;
      const stopped = finish(state, action.turn, state.lastEventId);
      // An answer stopped before its first token leaves nothing worth keeping.
      return {
        ...stopped,
        messages: stopped.messages.filter(
          (m) => !(m.id === action.turn.assistantId && m.content === ""),
        ),
      };
    }
    case "turn-failed":
      return {
        ...state,
        streaming: false,
        error: action.message,
        messages: state.messages.filter((m) => m.id !== action.turn.assistantId),
      };
  }
}

let localSeq = 0;
function localId(prefix: string): string {
  localSeq += 1;
  // Globally unique per streaming turn so reloaded chats never collide with an earlier `a-2`
  // occurrence key in localStorage or `chat_prism_occurrences`.
  const unique =
    typeof crypto !== "undefined" && typeof crypto.randomUUID === "function"
      ? crypto.randomUUID()
      : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  return `${prefix}-${unique}-${localSeq}`;
}

/**
 * Chat titles come from the first message, trimmed to one readable line; a files-only first
 * turn is named after its first file.
 */
export function titleFrom(
  text: string,
  attachments: readonly Pick<ChatAttachmentDto, "filename">[] = [],
): string {
  const line = text.trim().split("\n")[0] || attachments[0]?.filename || "";
  return line.length > 60 ? `${line.slice(0, 57).trimEnd()}…` : line;
}

export interface TurnInput {
  chatId: string | null;
  incognito: boolean;
  text: string;
  /** Underlying LLM picker id; `auto` leaves routing to the server. */
  model: string;
  /** Built-in default chat mode (`just-chat` | `knowledge-chat`), separate from `model`. */
  mode?: "just-chat" | "knowledge-chat" | null;
  /** Optional project binding for new chats. */
  projectId?: string | null;
  /** Optional agent binding for new chats & turns. */
  agentId?: string | null;
  /** `auto`: the server picks the agent for each turn (only for a new chat with no agent). */
  routing?: "auto" | null;
  /** Optional explicit KB IDs to ground this turn (ignored in Incognito). */
  kbIds?: readonly string[];
  /** Uploaded files for this turn; their ids go out as `attachmentIds`. */
  attachments?: readonly ChatAttachmentDto[];
  /** Explicit file ids; defaults to the ids of `attachments`. */
  attachmentIds?: readonly string[];
  /** Prisms attached from the workspace as context for this turn. */
  prismIds?: readonly string[];
  /** MCP tools explicitly enabled for this turn. */
  toolIds?: readonly string[];
  /** Design system the answer should follow. */
  designSystemId?: string | null;
  /** Whether saved memories may inform this turn; always off in Incognito. */
  useMemory?: boolean;
}

/** The optional context fields of `PostMessageRequest`, omitted when empty. */
export function contextFields(input: TurnInput): Partial<PostMessageRequest> {
  const list = (ids: readonly string[] | undefined) => (ids && ids.length > 0 ? [...ids] : null);
  const kbIds = input.incognito ? null : list(input.kbIds);
  const prismIds = list(input.prismIds);
  const toolIds = list(input.toolIds);
  const attachmentIds = list(input.attachmentIds ?? input.attachments?.map((a) => a.id));
  return {
    ...(attachmentIds ? { attachmentIds } : {}),
    ...(kbIds ? { kbIds } : {}),
    ...(prismIds ? { prismIds } : {}),
    ...(toolIds ? { toolIds } : {}),
    ...(input.designSystemId ? { designSystemId: input.designSystemId } : {}),
    ...(input.useMemory !== undefined ? { useMemory: input.useMemory && !input.incognito } : {}),
  };
}

/** Abort reason for opening another chat, as opposed to pressing Stop. */
export const LEFT_CHAT = new DOMException("The person opened another chat.", "AbortError");

/**
 * Sends one user turn: creates the chat on first send, then streams the run into `dispatch`.
 * Resolves with the chat it created (if any) so callers can add it to Recents.
 */
export async function runChatTurn(
  api: RantaiApi,
  input: TurnInput,
  dispatch: (action: ThreadAction) => void,
  signal?: AbortSignal,
  /** Called as soon as a new chat exists, before its answer streams, so the URL can follow. */
  onChatCreated?: (chat: ChatSessionDto, left: boolean) => void,
): Promise<ChatSessionDto | null> {
  const turn: Turn = { userId: localId("u"), assistantId: localId("a") };
  dispatch({ type: "user-sent", turn, text: input.text, attachments: input.attachments });
  // Stop lands at once, even if the stream body is slow to notice the abort.
  const onAbort = () => dispatch({ type: "stopped", turn });
  signal?.addEventListener("abort", onAbort, { once: true });
  let created: ChatSessionDto | null = null;
  let left = false;
  try {
    let chatId = input.chatId;
    if (!chatId) {
      created = await api.createChat({
        title: titleFrom(input.text, input.attachments),
        isIncognito: input.incognito,
        ...(input.projectId ? { projectId: input.projectId } : {}),
        ...(input.agentId ? { agentId: input.agentId } : {}),
      });
      left = signal?.reason === LEFT_CHAT;
      dispatch({ type: "chat-created", turn, chat: created });
      onChatCreated?.(created, left);
      chatId = created.id;
      // Stopped before the question went out; `onAbort` has already settled the thread.
      if (signal?.aborted && !left) return created;
    }
    const result = await api.sendChatMessageStream(
      chatId,
      {
        content: input.text,
        model: input.model === "auto" ? null : input.model,
        ...(input.mode ? { mode: input.mode } : {}),
        ...(input.agentId ? { agentId: input.agentId } : {}),
        ...(input.routing ? { routing: input.routing } : {}),
        ...contextFields(input),
      },
      (event) => {
        if (!signal?.aborted) dispatch({ type: "stream-event", turn, event });
      },
      // Leaving before the chat existed must not lose the question: it is still asked, unwatched.
      left ? undefined : signal,
    );
    // An abort can surface as a cut-short stream rather than a thrown AbortError.
    dispatch(signal?.aborted ? { type: "stopped", turn } : { type: "stream-ended", turn, result });
  } catch (err) {
    if ((err instanceof Error && err.name === "AbortError") || signal?.aborted) {
      dispatch({ type: "stopped", turn });
    } else {
      dispatch({ type: "turn-failed", turn, message: failureOf(err).message });
    }
  } finally {
    signal?.removeEventListener("abort", onAbort);
  }
  return created;
}

/** Rebuilds a thread from `GET /v1/chats/{id}` (opening a chat from Recents). */
export function threadFromDetail(detail: ChatDetailDto): ChatThread {
  return {
    ...emptyThread(detail.session.isIncognito),
    chatId: detail.session.id,
    messages: [...detail.messages]
      .sort((a, b) => a.seq - b.seq)
      .map((m) => ({
        id: m.id,
        role: m.role === "user" ? "user" : "assistant",
        content: m.content,
        status: "done",
        // The server stores a withdrawn answer as an empty tombstone; show it as withdrawn.
        ...(m.status === "retracted" ? { retracted: { reasonCode: "policy" } } : {}),
        ...(m.routedAgentId && m.routedAgentName
          ? {
              answeredBy: {
                agentId: m.routedAgentId,
                agentName: m.routedAgentName,
                step: m.routeStep ?? "named",
              },
            }
          : {}),
        ...(m.citations && m.citations.length > 0 ? { citations: m.citations } : {}),
        ...(m.attachments && m.attachments.length > 0 ? { attachments: m.attachments } : {}),
      })),
  };
}

/** Incognito chats never enter Recents, whether the flag came from us or the server. */
export function withCreatedChat(
  recents: readonly RecentChat[],
  chat: ChatSessionDto,
): RecentChat[] {
  if (chat.isIncognito || recents.some((r) => r.id === chat.id)) return [...recents];
  return [{ id: chat.id, title: chat.title || "Untitled chat" }, ...recents];
}

export interface SidebarData {
  recents: RecentChat[];
  projects: ProjectDto[];
}

export const EMPTY_SIDEBAR: SidebarData = { recents: [], projects: [] };

/** Live recents + projects; signed-out or offline sessions fall back to empty lists. */
export async function loadSidebar(api: RantaiApi): Promise<SidebarData> {
  const [chats, projects] = await Promise.all([
    settle(() => api.listChats()),
    settle(() => api.listProjects()),
  ]);
  return {
    recents:
      chats.kind === "ready"
        ? chats.data.data
            .filter((c) => !c.isIncognito)
            .map((c) => ({ id: c.id, title: c.title || "Untitled chat" }))
        : [],
    projects: projects.kind === "ready" ? projects.data.data : [],
  };
}
