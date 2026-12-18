// One chat turn from the person's side: ask it, watch it, stop it, or pick it up again later.
import {
  type AssetSelection,
  type ChatAttachmentDto,
  type ChatSessionDto,
  type PostMessageRequest,
  type PrismIntent,
  type PrismRef,
  REPLAY_LOST,
  newRunId,
} from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { type FollowOptions, type RunEnd, cancelRun, followRun } from "./chatRun";
import {
  STOP_FAILED,
  type ThreadAction,
  type ThreadMessage,
  type Turn,
  intentOf,
  threadFromDetail,
} from "./chatThread";

let localSeq = 0;
function localId(prefix: string): string {
  localSeq += 1;
  // Globally unique, so a turn never collides with one of another tab or an earlier visit.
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
  /** Saved images picked by hand, each with how this turn may use it (never in Incognito). */
  assetSelections?: readonly AssetSelection[];
  /** Prisms attached from the workspace as context for this turn. */
  prismIds?: readonly string[];
  /** Versioned Prism refs attached as context for this turn. */
  prismRefs?: readonly PrismRef[];
  /** Set when a control, not the text, asked for a new Prism or a change to one. */
  prismIntent?: PrismIntent | undefined;
  /** The Prism open beside the chat for an ordinary follow-up turn. */
  focusPrism?: PrismRef | null | undefined;
  /** Stored user message UUID when retrying an earlier turn verbatim. */
  retryOf?: string | null | undefined;
  /** Whether Prisms were enabled when this turn was sent (A4). */
  prismsEnabled?: boolean | undefined;
  /** MCP tools explicitly enabled for this turn. */
  toolIds?: readonly string[];
  /** Design system the answer should follow. */
  designSystemId?: string | null;
  /** Whether saved memories may inform this turn; always off in Incognito. */
  useMemory?: boolean;
}

/** Returns `id` only when it is a persisted server UUID (never a client-local turn id). */
export function persistedMessageId(id: string | undefined): string | null {
  return id && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(id)
    ? id
    : null;
}

/** Builds `SendExtras` for retrying an earlier user prompt, using `retryOf` when persisted. */
export function retryExtras(
  messages: readonly ThreadMessage[],
  prompt: string,
  attachments: readonly ChatAttachmentDto[] = [],
  retryOf?: string,
  currentPrismsEnabled?: boolean,
) {
  const original =
    (retryOf
      ? messages.find((m) => m.role === "user" && (m.storedId === retryOf || m.id === retryOf))
      : undefined) ?? messages.filter((m) => m.role === "user" && m.content === prompt).at(-1);
  const persisted = persistedMessageId(original?.storedId ?? retryOf);
  const prismIntent = original?.prismIntent ?? intentOf(messages, prompt);
  const prismsEnabled = persisted
    ? original?.prismsEnabled
    : currentPrismsEnabled !== undefined
      ? Boolean(prismIntent) || currentPrismsEnabled
      : undefined;
  return {
    prismIds: persisted ? ([] as string[]) : [...(original?.prismIds ?? [])],
    ...(persisted || !original?.prismRefs?.length ? {} : { prismRefs: [...original.prismRefs] }),
    ...(persisted || original?.focusPrism === undefined ? {} : { focusPrism: original.focusPrism }),
    attachments: [...attachments],
    prismIntent,
    ...(prismsEnabled !== undefined ? { prismsEnabled } : {}),
    retryOf: persisted,
  };
}
export function focusPrismFor(
  target: { type: "prism"; prismId: string; version: number | null } | { type: string } | null,
  extras: {
    prismIntent?: PrismIntent | undefined;
    retryOf?: string | null | undefined;
    focusPrism?: PrismRef | null | undefined;
  },
): PrismRef | null | undefined {
  if (extras.focusPrism !== undefined) return extras.focusPrism;
  if (!extras.prismIntent && !extras.retryOf && target?.type === "prism" && "prismId" in target) {
    return { prismId: target.prismId, ...(target.version ? { version: target.version } : {}) };
  }
  return extras.focusPrism;
}

/** The optional context fields of `PostMessageRequest`, omitted when empty. */
export function contextFields(input: TurnInput): Partial<PostMessageRequest> {
  const list = (ids: readonly string[] | undefined) => (ids && ids.length > 0 ? [...ids] : null);
  const kbIds = input.incognito ? null : list(input.kbIds);
  const prismIds = list(input.prismIds);
  const prismRefs = input.prismRefs && input.prismRefs.length > 0 ? [...input.prismRefs] : null;
  const toolIds = list(input.toolIds);
  const attachmentIds = list(input.attachmentIds ?? input.attachments?.map((a) => a.id));
  const assetSelections =
    !input.incognito && input.assetSelections?.length ? [...input.assetSelections] : null;
  return {
    ...(attachmentIds ? { attachmentIds } : {}),
    ...(assetSelections ? { assetSelections } : {}),
    ...(kbIds ? { kbIds } : {}),
    ...(prismIds ? { prismIds } : {}),
    ...(prismRefs ? { prismRefs } : {}),
    ...(input.prismIntent ? { prismIntent: input.prismIntent } : {}),
    ...(input.focusPrism ? { focusPrism: input.focusPrism } : {}),
    ...(input.retryOf ? { retryOf: input.retryOf } : {}),
    ...(toolIds ? { toolIds } : {}),
    ...(input.designSystemId ? { designSystemId: input.designSystemId } : {}),
    ...(input.useMemory !== undefined ? { useMemory: input.useMemory && !input.incognito } : {}),
  };
}

/** Abort reason for opening another chat, as opposed to pressing Stop. */
export const LEFT_CHAT = new DOMException("The person opened another chat.", "AbortError");
/** Abort reason for signing out: like leaving, but nothing more is sent in the person's name. */
export const SIGNED_OUT = new DOMException("The person signed out.", "AbortError");

const isLeaving = (signal: AbortSignal | undefined) =>
  signal?.reason === LEFT_CHAT || signal?.reason === SIGNED_OUT;

/** How long the stored chat may take to arrive before the answer is called lost. */
const RELOAD_WAIT_MS = 15_000;

/**
 * Asks for the chat once more and shows it in place of the turn. An answer whose end was already
 * seen (`settled`) is whole on screen, so it stays as it is when the chat can't be read.
 */
async function reloadChat(
  api: RantaiApi,
  chatId: string,
  turn: Turn,
  dispatch: (action: ThreadAction) => void,
  settled = false,
): Promise<void> {
  const unread = () => {
    if (!settled) dispatch({ type: "lost", turn });
  };
  let timer: ReturnType<typeof setTimeout> | undefined;
  const tooLate = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error("The stored chat did not arrive.")), RELOAD_WAIT_MS);
  });
  const askedAt = Date.now();
  try {
    const detail = await Promise.race([api.getChat(chatId), tooLate]);
    if (detail.activeRunId) unread();
    else dispatch({ type: "reloaded", turn, thread: threadFromDetail(detail, askedAt) });
  } catch {
    unread();
  } finally {
    clearTimeout(timer);
  }
}

/**
 * How long a stopped run may take to end: its safety checks alone can take ten seconds. When the
 * server could not be told to stop, this is how long the answer may be silent.
 */
const STOP_WAIT_MS = 15_000;

interface WatchedRun {
  chatId: string;
  runId: string;
  turn: Turn;
  ask?: FollowOptions["ask"];
}

/**
 * Shows a run until it ends. Leaving (`LEFT_CHAT`, `SIGNED_OUT`) only stops watching; any other
 * abort is the person pressing Stop, which ends the run on the server. The answer stays provisional
 * until the server says how it ended, because it can still be masked or withdrawn.
 */
async function watchRun(
  api: RantaiApi,
  { chatId, runId, turn, ask }: WatchedRun,
  dispatch: (action: ThreadAction) => void,
  signal?: AbortSignal,
): Promise<RunEnd | "left"> {
  const wire = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let stopping = false;
  let heard = false;
  let unstoppable = false;
  let replayLost = false;
  let over = false;

  let giveUp: (end: RunEnd) => void = () => undefined;
  const gaveUp = new Promise<RunEnd>((resolve) => {
    giveUp = resolve;
  });
  const giveUpLater = () => {
    clearTimeout(timer);
    timer = setTimeout(() => {
      wire.abort();
      giveUp("gone");
    }, STOP_WAIT_MS);
  };

  const follow = async (): Promise<RunEnd> => {
    const end = await Promise.race([
      gaveUp,
      followRun({
        api,
        chatId,
        runId,
        ...(ask ? { ask } : {}),
        mayAsk: () => !stopping,
        signal: wire.signal,
        onLink: (up) => dispatch({ type: "link", turn, up }),
        onEvent: (event) => {
          if (wire.signal.aborted) return;
          heard = true;
          if (unstoppable) giveUpLater();
          replayLost = event.type === "failed" && event.reason === REPLAY_LOST;
          if (!replayLost) dispatch({ type: "stream-event", turn, event });
        },
      }),
    ]).finally(() => {
      over = true;
      clearTimeout(timer);
    });
    if (replayLost) return "gone";
    if (end !== "gone" || !stopping || heard) return end;
    // Stopped before the server had the question: the chat holds nothing to read back.
    dispatch({ type: "stopped", turn });
    return "cancelled";
  };

  const left = new Promise<"left">((resolve) => {
    const onAbort = () => {
      if (isLeaving(signal)) {
        wire.abort();
        return resolve("left");
      }
      stopping = true;
      dispatch({ type: "stopping", turn });
      giveUpLater();
      void cancelRun(api, chatId, runId).then((status) => {
        if (status !== null || wire.signal.aborted || over) return;
        // An answer that is arriving goes on, so it is followed for as long as it does.
        unstoppable = true;
        dispatch({ type: "notice", turn, message: STOP_FAILED });
      });
    };
    if (signal?.aborted) onAbort();
    else signal?.addEventListener("abort", onAbort, { once: true });
  });
  return Promise.race([follow(), left]);
}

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
  /** Aborted at sign-out, also when the person had left this chat before. */
  session?: AbortSignal,
): Promise<ChatSessionDto | null> {
  const turn: Turn = { userId: localId("u"), assistantId: localId("a") };
  const { text, attachments, prismIds, prismRefs, focusPrism, prismIntent, prismsEnabled } = input;
  dispatch({
    type: "user-sent",
    turn,
    text,
    attachments,
    prismIds,
    prismRefs,
    focusPrism,
    prismIntent,
    prismsEnabled,
  });
  // While the chat is still being created nothing has been asked, so Stop lands at once.
  const onAbort = () => {
    if (!isLeaving(signal)) dispatch({ type: "stopped", turn });
  };
  signal?.addEventListener("abort", onAbort, { once: true });
  const runId = newRunId();
  const question: PostMessageRequest = {
    content: input.text,
    model: input.model === "auto" ? null : input.model,
    runId,
    ...(input.mode ? { mode: input.mode } : {}),
    ...(input.agentId ? { agentId: input.agentId } : {}),
    ...(input.routing ? { routing: input.routing } : {}),
    ...contextFields(input),
  };
  let created: ChatSessionDto | null = null;
  try {
    let chatId = input.chatId;
    if (!chatId) {
      created = await api.createChat({
        title: titleFrom(input.text, input.attachments),
        isIncognito: input.incognito,
        ...(input.projectId ? { projectId: input.projectId } : {}),
        ...(input.agentId ? { agentId: input.agentId } : {}),
      });
      const left = isLeaving(signal);
      dispatch({ type: "chat-created", turn, chat: created });
      onChatCreated?.(created, left);
      chatId = created.id;
      if (signal?.reason === LEFT_CHAT && !session?.aborted) {
        // Leaving before the chat existed must not lose the question: it is still asked, unwatched.
        await api.sendChatMessageStream(chatId, question, () => undefined);
        return created;
      }
      // Stopped or signed out before the question went out; there is nothing to watch.
      if (signal?.aborted) return created;
    }
    signal?.removeEventListener("abort", onAbort);
    const target = chatId;
    const end = await watchRun(
      api,
      {
        chatId: target,
        runId,
        turn,
        ask: (onEvent, wire) => api.sendChatMessageStream(target, question, onEvent, wire),
      },
      dispatch,
      signal,
    );
    if (end === "gone") await reloadChat(api, chatId, turn, dispatch);
  } catch (err) {
    dispatch({ type: "turn-failed", turn, message: failureOf(err).message });
  } finally {
    signal?.removeEventListener("abort", onAbort);
  }
  return created;
}

/** Picks up a turn that was still being answered when its chat was opened. */
export async function rejoinChatRun(
  api: RantaiApi,
  run: { chatId: string; runId: string },
  dispatch: (action: ThreadAction) => void,
  signal: AbortSignal,
): Promise<void> {
  const turn: Turn = { userId: localId("u"), assistantId: localId("a") };
  dispatch({ type: "rejoined", turn });
  try {
    const end = await watchRun(api, { ...run, turn }, dispatch, signal);
    // The frames carry no uploaded files; the stored question does.
    const settled = end !== "failed" && end !== "gone";
    if (settled || end === "gone") await reloadChat(api, run.chatId, turn, dispatch, settled);
  } catch {
    dispatch({ type: "lost", turn });
  }
}
