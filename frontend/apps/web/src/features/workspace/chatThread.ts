import type {
  ChatAttachmentDto,
  ChatCitationDto,
  ChatDetailDto,
  ChatSessionDto,
  ChatStreamEvent,
  ImageProposalDto,
  PrismIntent,
  PrismRef,
  ProjectDto,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import { settle } from "../../lib/resource";
import { type Retraction, applyRedaction } from "./answerGuard";
import type { Score, ScoreWriter } from "./answerScores";
import type { RecentChat } from "./data";
import { type ToolCallTrace, applyToolEvent, settleToolCalls } from "./toolCalls";

export interface ThreadMessage {
  id: string;
  role: "user" | "assistant" | "tool";
  motionPrismId?: string;
  /** A `generate_image` proposal card, on its stored tool message or on the job it approved. */
  imageProposal?: ImageProposalDto;
  /** On the durable job tool message: the job to read back after a reload, never to start. */
  imageJobId?: string;
  /** On the durable job tool message: the proposal that job approved. */
  imageProposalId?: string;
  content: string;
  /** `sending` until the server echoes the persisted (redacted) user text back. */
  status: "sending" | "streaming" | "done" | "failed";
  /** Grounded KB citations attached to assistant turns (always empty in Incognito). */
  citations?: readonly ChatCitationDto[];
  /** Files uploaded with a user turn (`POST /v1/files`), rendered above the prompt. */
  attachments?: readonly ChatAttachmentDto[];
  /** Prisms attached to this user turn, so Retry can resend them before a server id exists. */
  prismIds?: readonly string[];
  /** Versioned Prism refs attached to this user turn. */
  prismRefs?: readonly PrismRef[];
  /** The Prism open beside the chat when this user turn was sent. */
  focusPrism?: PrismRef | null;
  /** What a control asked for with this user turn, so Retry asks for the same. */
  prismIntent?: PrismIntent;
  /** Whether Prisms were on for this user turn (`requestContext.prismsEnabled`). */
  prismsEnabled?: boolean;
  /** Tool steps the agent took for this answer, live while it streams. */
  toolCalls?: readonly ToolCallTrace[];
  /** The agent Auto routed this answer to, from the run's `route` frame. */
  answeredBy?: { agentId: string; agentName: string; step: string };
  /** Set when a guardrail withdrew this answer; its text, sources and steps are already dropped. */
  retracted?: Retraction;
  /** The person stopped this turn. On a user message: before any answer text existed. */
  stopped?: boolean;
  /** The model reached its output limit, so this answer is only its first part. */
  cutOff?: boolean;
  /** Artifacts closed between tool steps: drafts, never saved. */
  draftOrdinals?: readonly number[];
  /** The id this answer was stored under, when it differs from `id`, which stays put. */
  storedId?: string;
  /** The stored answer's id, once it can be scored. It may differ from `id`, which stays put. */
  scoreId?: string;
  score?: Score;
  scoreFailed?: boolean;
}

export interface ChatThread {
  chatId: string | null;
  incognito: boolean;
  messages: ThreadMessage[];
  /** When a saved chat was asked for; scores saved since are missing from it. */
  askedAt?: number;
  streaming: boolean;
  error: string | null;
  /** The connection to the running answer is down and being restored. */
  reconnecting: boolean;
  /** Stop was pressed; the server is ending the answer and may still mask or withdraw it. */
  stopping: boolean;
}

export interface Turn {
  userId: string;
  assistantId: string;
}

export type ThreadAction =
  | { type: "reset"; incognito: boolean }
  | { type: "load"; thread: ChatThread }
  | { type: "motion-preview"; chatId: string; id: string; prismId: string; content: string }
  | {
      type: "user-sent";
      turn: Turn;
      text: string;
      attachments?: readonly ChatAttachmentDto[] | undefined;
      prismIds?: readonly string[] | undefined;
      prismRefs?: readonly PrismRef[] | undefined;
      focusPrism?: PrismRef | null | undefined;
      prismIntent?: PrismIntent | undefined;
      prismsEnabled?: boolean | undefined;
    }
  | { type: "chat-created"; turn: Turn; chat: ChatSessionDto }
  | { type: "stream-event"; turn: Turn; event: ChatStreamEvent }
  /** Rejoins a turn that was running before this thread was opened; its frames fill both messages. */
  | { type: "rejoined"; turn: Turn }
  | { type: "link"; turn: Turn; up: boolean }
  /** The stored chat replaces what streamed, unless a newer turn has begun. */
  | { type: "reloaded"; turn: Turn; thread: ChatThread }
  /** The run can't be followed to its end; keep what arrived. */
  | { type: "lost"; turn: Turn }
  | { type: "scored"; scoreId: string; score: Score; failed: boolean }
  /** Says something about the turn without changing it. */
  | { type: "notice"; turn: Turn; message: string }
  | { type: "turn-failed"; turn: Turn; message: string }
  /** The person pressed Stop. The answer settles once the server has ended and checked it. */
  | { type: "stopping"; turn: Turn }
  /** Nothing reached the server, so there is nothing left to wait for. */
  | { type: "stopped"; turn: Turn };

export function emptyThread(incognito = false): ChatThread {
  return {
    chatId: null,
    incognito,
    messages: [],
    streaming: false,
    error: null,
    reconnecting: false,
    stopping: false,
  };
}

/** The thread-wide end of a turn. A late report about an older turn must not end a newer one. */
function ended(state: ChatThread, turn: Turn, error = state.error): ChatThread {
  return isLatest(state, turn)
    ? { ...state, streaming: false, reconnecting: false, stopping: false, error }
    : state;
}

export const STREAM_FAILED = "Agents couldn't finish this response. Try sending it again.";
export const STREAM_LOST =
  "The connection dropped. Reload the page to see the rest of this answer.";
export const STOP_FAILED = "Couldn't reach the server to stop this answer. It may still finish.";

function patch(
  messages: ThreadMessage[],
  id: string,
  change: (m: ThreadMessage) => ThreadMessage,
): ThreadMessage[] {
  return messages.map((m) => (m.id === id ? change(m) : m));
}

function applyEvent(state: ChatThread, turn: Turn, event: ChatStreamEvent): ChatThread {
  switch (event.type) {
    case "delta": {
      const user = state.messages.find((m) => m.id === turn.userId);
      // The run's first delta is the server's persisted copy of the user turn.
      if (user?.status === "sending") {
        return {
          ...state,
          messages: patch(state.messages, turn.userId, (m) => ({
            ...m,
            content: event.text,
            status: "done",
          })),
        };
      }
      return {
        ...state,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          content: m.content + event.text,
        })),
      };
    }
    case "citations":
      return {
        ...state,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          citations: event.citations,
        })),
      };
    case "tool_call":
    case "tool_result":
      return {
        ...state,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          toolCalls: applyToolEvent(m.toolCalls ?? [], event),
        })),
      };
    case "route":
      return {
        ...state,
        messages: patch(state.messages, turn.assistantId, (m) => ({
          ...m,
          answeredBy: { agentId: event.agentId, agentName: event.agentName, step: event.step },
        })),
      };
    case "retract":
      // Only the main answer exists today; tie answers (slot 1) arrive with the router.
      if (event.slot !== 0) return state;
      return {
        ...state,
        messages: patch(state.messages, turn.assistantId, (m) => {
          const { citations: _c, toolCalls: _t, ...rest } = m;
          return { ...rest, content: "", retracted: { reasonCode: event.reasonCode } };
        }),
      };
    case "redact":
      if (event.slot !== 0) return state;
      return {
        ...state,
        messages: patch(state.messages, turn.assistantId, (m) =>
          m.retracted
            ? m
            : { ...m, content: applyRedaction(m.content, event.start, event.end, event.label) },
        ),
      };
    case "failed":
      return {
        ...ended(state, turn, STREAM_FAILED),
        messages: patch(state.messages, turn.assistantId, (m) =>
          settled({ ...m, status: "failed" }),
        ),
      };
    case "done":
      return scorable(stored(finish(state, turn), turn, event), turn, event.assistantMessageId);
    case "truncated": {
      const over = stored(finish(state, turn), turn, event);
      return {
        ...over,
        messages: patch(over.messages, turn.assistantId, (m) => ({ ...m, cutOff: true })),
      };
    }
    case "cancelled":
      return stored(stop(state, turn), turn, event);
    default:
      return state;
  }
}

/** No tool step keeps spinning once its answer has ended. */
function settled(m: ThreadMessage): ThreadMessage {
  return m.toolCalls ? { ...m, toolCalls: settleToolCalls(m.toolCalls) } : m;
}

/** Ends a turn its author stopped. A repeated stop, or one for a settled turn, changes nothing. */
function stop(state: ChatThread, turn: Turn): ChatThread {
  const answer = state.messages.find((m) => m.id === turn.assistantId);
  if (answer?.status !== "streaming") return state;
  // An answer stopped before its first token leaves only the question, which then says so.
  const empty = answer.content === "" && !answer.retracted;
  const marked = empty ? turn.userId : turn.assistantId;
  const over = finish(state, turn);
  return {
    ...over,
    messages: patch(over.messages, marked, (m) => ({ ...m, stopped: true })).filter(
      (m) => !(empty && m.id === turn.assistantId),
    ),
  };
}

function stored(
  state: ChatThread,
  turn: Turn,
  ids: { userMessageId: string | null; assistantMessageId: string | null },
): ChatThread {
  if (state.incognito || (!ids.userMessageId && !ids.assistantMessageId)) return state;
  return {
    ...state,
    messages: state.messages.map((m) => {
      if (m.id === turn.userId && ids.userMessageId) return { ...m, storedId: ids.userMessageId };
      if (m.id === turn.assistantId && ids.assistantMessageId)
        return { ...m, storedId: ids.assistantMessageId };
      return m;
    }),
  };
}

/** A finished answer by a known agent can be scored; Incognito keeps nothing to score. */
function scorable(state: ChatThread, turn: Turn, scoreId: string | null): ChatThread {
  if (!scoreId || state.incognito) return state;
  return {
    ...state,
    messages: patch(state.messages, turn.assistantId, (m) =>
      m.status === "done" && m.answeredBy && !m.retracted && !m.stopped ? { ...m, scoreId } : m,
    ),
  };
}

function finish(state: ChatThread, turn: Turn): ChatThread {
  return {
    ...ended(state, turn),
    messages: state.messages.map((m) =>
      m.id === turn.userId || m.id === turn.assistantId
        ? settled({ ...m, status: m.status === "failed" ? "failed" : "done" })
        : m,
    ),
  };
}

/** A turn reports back after the person may have moved on; it only speaks for its own thread. */
function isStale(state: ChatThread, action: ThreadAction): boolean {
  if (!("turn" in action) || action.type === "user-sent" || action.type === "rejoined")
    return false;
  const { userId, assistantId } = action.turn;
  return !state.messages.some((m) => m.id === userId || m.id === assistantId);
}

function isLatest(state: ChatThread, turn: Turn): boolean {
  let index = state.messages.length - 1;
  while (state.messages[index]?.role === "tool") index--;
  const last = state.messages[index]?.id;
  return last === turn.userId || last === turn.assistantId;
}

/** What a control asked for with the latest question that has this text. */
export function intentOf(
  messages: readonly ThreadMessage[],
  question: string,
): PrismIntent | undefined {
  const asked = messages.filter((m) => m.role === "user" && m.content === question);
  return asked.at(-1)?.prismIntent;
}

/** Whether Prisms were enabled for the user turn that asked for `assistantId`. */
export function turnPrismsEnabled(
  messages: readonly ThreadMessage[],
  assistantId: string,
  fallback: boolean,
): boolean {
  const idx = messages.findIndex((m) => m.id === assistantId);
  for (let i = idx - 1; i >= 0; i -= 1) {
    const m = messages[i];
    if (m?.role === "user") return Boolean(m.prismIntent) || (m.prismsEnabled ?? fallback);
  }
  return fallback;
}

export function threadReducer(state: ChatThread, action: ThreadAction): ChatThread {
  if (isStale(state, action)) return state;
  switch (action.type) {
    case "reset":
      return emptyThread(action.incognito);
    case "motion-preview":
      if (
        state.incognito ||
        state.chatId !== action.chatId ||
        state.messages.some((m) => m.id === action.id)
      )
        return state;
      return {
        ...state,
        messages: [
          ...state.messages,
          {
            id: action.id,
            role: "tool",
            motionPrismId: action.prismId,
            content: action.content,
            status: "done",
          },
        ],
      };
    case "load":
      return action.thread;
    case "user-sent":
      return {
        ...state,
        streaming: true,
        error: null,
        reconnecting: false,
        stopping: false,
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
            ...(action.prismIds && action.prismIds.length > 0 ? { prismIds: action.prismIds } : {}),
            ...(action.prismRefs && action.prismRefs.length > 0
              ? { prismRefs: action.prismRefs }
              : {}),
            ...(action.focusPrism !== undefined ? { focusPrism: action.focusPrism } : {}),
            ...(action.prismIntent ? { prismIntent: action.prismIntent } : {}),
            ...(action.prismsEnabled !== undefined ? { prismsEnabled: action.prismsEnabled } : {}),
          },
          { id: action.turn.assistantId, role: "assistant", content: "", status: "streaming" },
        ],
      };
    case "chat-created":
      return { ...state, chatId: action.chat.id, incognito: action.chat.isIncognito };
    case "stream-event":
      return applyEvent(state, action.turn, action.event);
    case "rejoined":
      return {
        ...state,
        streaming: true,
        error: null,
        reconnecting: false,
        stopping: false,
        messages: [
          ...state.messages,
          // Empty until the first frame, which carries the question as it was asked.
          { id: action.turn.userId, role: "user", content: "", status: "sending" },
          { id: action.turn.assistantId, role: "assistant", content: "", status: "streaming" },
        ],
      };
    case "link":
      return state.streaming && isLatest(state, action.turn)
        ? { ...state, reconnecting: !action.up }
        : state;
    case "reloaded":
      return isLatest(state, action.turn) ? action.thread : state;
    case "lost":
      return {
        ...ended(state, action.turn, STREAM_LOST),
        messages: patch(state.messages, action.turn.assistantId, (m) =>
          settled({ ...m, status: "failed" }),
        ),
      };
    case "scored":
      return {
        ...state,
        messages: state.messages.map((m) =>
          m.scoreId === action.scoreId
            ? { ...m, score: action.score, scoreFailed: action.failed }
            : m,
        ),
      };
    case "notice":
      return isLatest(state, action.turn) ? { ...state, error: action.message } : state;
    case "stopping":
      return state.streaming && isLatest(state, action.turn) ? { ...state, stopping: true } : state;
    case "stopped":
      return stop(state, action.turn);
    case "turn-failed":
      return {
        ...ended(state, action.turn, action.message),
        messages: state.messages.filter((m) => m.id !== action.turn.assistantId),
      };
  }
}

/** Rebuilds a thread from `GET /v1/chats/{id}` (opening a chat from Recents). */
export function threadFromDetail(detail: ChatDetailDto, askedAt = Date.now()): ChatThread {
  return {
    ...emptyThread(detail.session.isIncognito),
    askedAt,
    chatId: detail.session.id,
    messages: [...detail.messages]
      .sort((a, b) => a.seq - b.seq)
      .map((m) => ({
        id: m.id,
        role: m.role === "user" ? "user" : m.role === "tool" ? "tool" : "assistant",
        ...(m.role === "tool" && m.motionPrismId ? { motionPrismId: m.motionPrismId } : {}),
        ...(m.role === "tool" && m.imageProposal ? { imageProposal: m.imageProposal } : {}),
        ...(m.role === "tool" && m.imageGenerationJobId
          ? { imageJobId: m.imageGenerationJobId }
          : {}),
        ...(m.role === "tool" && m.imageProposalId ? { imageProposalId: m.imageProposalId } : {}),
        content: m.content,
        status: m.finishOutcome === "failed" ? "failed" : "done",
        ...(m.finishOutcome === "truncated" ? { cutOff: true } : {}),
        ...(m.prismDraftOrdinals?.length ? { draftOrdinals: m.prismDraftOrdinals } : {}),
        ...(m.canScore ? { scoreId: m.id, score: m.score ?? null } : {}),
        ...(m.isStopped ? { stopped: true } : {}),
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
        ...(m.requestContext?.prismRefs?.length ? { prismRefs: m.requestContext.prismRefs } : {}),
        ...(m.requestContext?.focusPrism ? { focusPrism: m.requestContext.focusPrism } : {}),
        ...(m.requestContext?.prismIntent ? { prismIntent: m.requestContext.prismIntent } : {}),
        ...(typeof m.requestContext?.prismsEnabled === "boolean"
          ? { prismsEnabled: m.requestContext.prismsEnabled }
          : {}),
      })),
  };
}

/** A stored chat may have been read before the reader's last scores were saved; those win. */
export function withScores(thread: ChatThread, scores: Pick<ScoreWriter, "newer">): ChatThread {
  const { askedAt = Date.now() } = thread;
  return {
    ...thread,
    messages: thread.messages.map((m) => {
      const score = m.scoreId ? scores.newer(m.scoreId, askedAt) : undefined;
      return score === undefined ? m : { ...m, score };
    }),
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
