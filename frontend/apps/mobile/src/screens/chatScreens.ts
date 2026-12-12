//! Chat list and chat thread controllers.
//!
//! Both read the live `MobileApi` through an `ApiSource` on every call, so after an account switch
//! they talk to the new account only. Results that land after `reset()` (or that the closed facade
//! fences with `StaleSessionError`) are dropped instead of rendered.

import type {
  ChatDetailDto,
  ChatMessageDto,
  ChatSessionDto,
  ChatStreamEvent,
} from "@rantai/api-client";
import type { MobileApi } from "../api/mobileApi";
import { StaleSessionError } from "../api/mobileApi";
import { ChatRunSession, type SetTimer } from "../api/runStream";
import type { AppStateStatus, CursorStore } from "../stream/sseResume";
import type { MobileRoute } from "./navigation";
import { type AccountScoped, Observable } from "./observable";

export type ApiSource = () => MobileApi | null;

export class NotSignedInError extends Error {
  override readonly name = "NotSignedInError";
}

export function requireApi(source: ApiSource): MobileApi {
  const api = source();
  if (api === null || api.isClosed) throw new NotSignedInError("no active account");
  return api;
}

export type LoadStatus = "idle" | "loading" | "refreshing" | "ready" | "error";

export interface ChatListState {
  readonly status: LoadStatus;
  readonly items: readonly ChatSessionDto[];
  readonly nextCursor: string | null;
  readonly error: unknown;
}

export interface StartChatInput {
  readonly title?: string;
  readonly incognito?: boolean;
  readonly projectId?: string;
}

const EMPTY_LIST: ChatListState = Object.freeze({
  status: "idle",
  items: Object.freeze([]),
  nextCursor: null,
  error: null,
});

export class ChatListController extends Observable<ChatListState> implements AccountScoped {
  private generation = 0;

  constructor(private readonly source: ApiSource) {
    super(EMPTY_LIST);
  }

  load(): Promise<void> {
    return this.fetchPage("loading", undefined);
  }

  /** Pull-to-refresh: replaces the list with the first page. */
  refresh(): Promise<void> {
    return this.fetchPage("refreshing", undefined);
  }

  async loadMore(): Promise<void> {
    const cursor = this.state.nextCursor;
    if (cursor === null || this.state.status === "loading") return;
    await this.fetchPage("loading", cursor);
  }

  /** Creates a chat and returns the thread route. Incognito chats never enter the list. */
  async startChat(input: StartChatInput = {}): Promise<MobileRoute> {
    const generation = this.generation;
    const chat = await requireApi(this.source).createChat({
      ...(input.title !== undefined ? { title: input.title } : {}),
      ...(input.incognito === true ? { isIncognito: true } : {}),
      ...(input.projectId !== undefined ? { projectId: input.projectId } : {}),
    });
    if (generation === this.generation && !chat.isIncognito) {
      this.patch({ items: [chat, ...this.state.items.filter((c) => c.id !== chat.id)] });
    }
    return { name: "chat_thread", chatId: chat.id };
  }

  reset(): void {
    this.generation += 1;
    this.set(EMPTY_LIST);
  }

  private async fetchPage(status: LoadStatus, cursor: string | undefined): Promise<void> {
    const generation = this.generation;
    this.patch({ status, error: null });
    try {
      const page = await requireApi(this.source).listChats(cursor);
      if (generation !== this.generation) return;
      // The server already omits incognito chats; filtering again keeps that a client invariant.
      const visible = page.data.filter((c) => !c.isIncognito);
      const items = cursor === undefined ? visible : [...this.state.items, ...visible];
      this.set({ status: "ready", items, nextCursor: page.nextCursor ?? null, error: null });
    } catch (err) {
      if (generation !== this.generation || err instanceof StaleSessionError) return;
      this.patch({ status: "error", error: err });
    }
  }
}

export type MessageRole = "user" | "assistant" | "system" | "tool";
export type MessageStatus = "complete" | "streaming" | "failed";

export interface MessageItem {
  readonly key: string;
  readonly role: MessageRole;
  readonly text: string;
  readonly status: MessageStatus;
  readonly toolCalls: readonly string[];
  /** A guardrail withdrew this answer; `text` is empty and the UI shows a notice instead. */
  readonly retracted?: boolean;
}

export type StreamingStatus =
  | "idle"
  | "streaming"
  | "suspended"
  | "reconnecting"
  | "refetching"
  | "failed";

export interface ChatThreadState {
  readonly status: LoadStatus;
  readonly session: ChatSessionDto | null;
  readonly messages: readonly MessageItem[];
  readonly streaming: StreamingStatus;
  /** Stop was pressed; the answer stays provisional until the server has ended the run. */
  readonly stopping: boolean;
  readonly error: unknown;
  /** Set when the last send failed; `retry()` resends it. */
  readonly retryContent: string | null;
}

export interface ChatThreadConfig {
  readonly source: ApiSource;
  readonly chatId: string;
  readonly cursors?: CursorStore;
  readonly setTimer?: SetTimer;
  readonly now?: () => number;
  readonly graceWindowMs?: number;
}

/** The keys of a turn's two rows while they have no stored message yet. */
function rowKeys(seq: number) {
  return { userKey: `local-user-${seq}`, replyKey: `local-reply-${seq}` };
}

function toRole(role: string): MessageRole {
  return role === "user" || role === "system" || role === "tool" ? role : "assistant";
}

export function toMessageItem(message: ChatMessageDto): MessageItem {
  return {
    key: message.id,
    role: toRole(message.role),
    text: message.content,
    status: "complete",
    toolCalls: [],
    ...(message.status === "retracted" ? { retracted: true } : {}),
  };
}

const INITIAL_THREAD: ChatThreadState = Object.freeze({
  status: "idle",
  session: null,
  messages: Object.freeze([]),
  streaming: "idle",
  stopping: false,
  error: null,
  retryContent: null,
});

export class ChatThreadController extends Observable<ChatThreadState> implements AccountScoped {
  private run: ChatRunSession | null = null;
  private localSeq = 0;
  private disposed = false;
  /** The run the failed question was sent under; a retry reuses it, so it is asked once. */
  private retryRunId: string | undefined;

  constructor(private readonly config: ChatThreadConfig) {
    super(INITIAL_THREAD);
  }

  get chatId(): string {
    return this.config.chatId;
  }

  async load(): Promise<void> {
    this.patch({ status: "loading", error: null });
    try {
      const detail = await requireApi(this.config.source).getChat(this.config.chatId);
      if (this.disposed) return;
      if (!this.isBusy()) return this.show(detail);
      // An answer is on its way here already; only what came before it is new. Earlier turns asked
      // from here are stored by now, so of the local rows only this turn's are kept.
      const { userKey, replyKey } = rowKeys(this.localSeq);
      this.patch({
        status: "ready",
        session: detail.session,
        messages: [
          ...detail.messages.map(toMessageItem),
          ...this.state.messages.filter((m) => m.key === userKey || m.key === replyKey),
        ],
      });
    } catch (err) {
      if (!this.disposed && !(err instanceof StaleSessionError)) {
        this.patch({ status: "error", error: err });
      }
    }
  }

  /** Shows the stored chat, and goes on with the answer the server is still writing. */
  private show(detail: ChatDetailDto): void {
    this.patch({
      status: "ready",
      session: detail.session,
      messages: detail.messages.map(toMessageItem),
      streaming: "idle",
      stopping: false,
    });
    if (detail.activeRunId) this.join(detail.activeRunId);
  }

  private join(runId: string): void {
    this.localSeq += 1;
    const run = this.newRun(requireApi(this.config.source), this.localSeq);
    this.patch({ streaming: "streaming", stopping: false, error: null, retryContent: null });
    run.join(runId);
  }

  private newRun(api: MobileApi, seq: number): ChatRunSession {
    const { cursors, setTimer, now, graceWindowMs } = this.config;
    const run = new ChatRunSession({
      api,
      chatId: this.config.chatId,
      onEvent: (event) => this.onEvent(run, seq, event),
      onState: () => {
        if (this.run === run) this.sync();
      },
      onRefetch: (chat, reason) => {
        if (this.run !== run) return;
        // Only a long pause is worth joining again; after the other reasons the frames are gone.
        if (chat !== null && reason === "grace_expired") return this.show(chat);
        this.patch({
          ...(chat !== null ? { session: chat.session } : {}),
          messages:
            chat?.messages.map(toMessageItem) ??
            this.state.messages.map((m) =>
              m.status === "streaming" ? { ...m, status: "failed" as const } : m,
            ),
          streaming: chat === null ? "failed" : "idle",
          stopping: false,
        });
      },
      ...(cursors !== undefined ? { cursors } : {}),
      ...(setTimer !== undefined ? { setTimer } : {}),
      ...(now !== undefined ? { now } : {}),
      ...(graceWindowMs !== undefined ? { graceWindowMs } : {}),
    });
    this.run?.dispose();
    this.run = run;
    return run;
  }

  /** Sends one message and streams the reply. Resolves when the first connection ends. */
  send(content: string): Promise<void> {
    return this.ask(content);
  }

  private async ask(content: string, repeatOf?: string): Promise<void> {
    const text = content.trim();
    if (text === "" || this.disposed || this.isBusy()) return;
    const api = requireApi(this.config.source);
    this.retryRunId = undefined;
    this.localSeq += 1;
    const { userKey, replyKey } = rowKeys(this.localSeq);
    const run = this.newRun(api, this.localSeq);
    this.patch({
      messages: [
        ...this.state.messages,
        { key: userKey, role: "user", text, status: "complete", toolCalls: [] },
        { key: replyKey, role: "assistant", text: "", status: "streaming", toolCalls: [] },
      ],
      streaming: "streaming",
      stopping: false,
      error: null,
      retryContent: null,
    });
    await run.send(text, repeatOf);
    if (this.run !== run || this.disposed) return;
    if (run.error !== null) {
      // Failed before any frame: drop both optimistic rows so retry does not duplicate them.
      this.patch({
        messages: this.state.messages.filter((m) => m.key !== userKey && m.key !== replyKey),
        streaming: "failed",
        stopping: false,
        error: run.error,
        retryContent: text,
      });
      this.retryRunId = run.currentRunId ?? undefined;
      run.dispose();
      this.run = null;
      return;
    }
    this.sync();
  }

  retry(): Promise<void> {
    const content = this.state.retryContent;
    if (content === null) return Promise.resolve();
    this.patch({ retryContent: null, streaming: "idle" });
    return this.ask(content, this.retryRunId);
  }

  /** Wire to React Native `AppState`; backgrounding closes the socket, foreground resumes it. */
  appState(status: AppStateStatus): void {
    this.run?.appState(status);
    this.sync();
  }

  /** Ends the answer on the server. What was written so far stays, once it has been checked. */
  stop(): void {
    if (this.run === null || !this.isBusy() || this.state.stopping) return;
    this.run.stop();
    this.patch({ stopping: true });
  }

  /** Resolves once the active run's current connection and its effects have settled. */
  async idle(): Promise<void> {
    const run = this.run;
    if (run === null) return;
    await run.idle();
    await run.controller.settled();
    this.sync();
  }

  reset(): void {
    this.dispose();
  }

  dispose(): void {
    this.disposed = true;
    this.run?.dispose();
    this.run = null;
  }

  private isBusy(): boolean {
    const s = this.state.streaming;
    return s === "streaming" || s === "suspended" || s === "reconnecting" || s === "refetching";
  }

  private onEvent(run: ChatRunSession, seq: number, event: ChatStreamEvent): void {
    if (this.run !== run || this.disposed) return;
    const { userKey, replyKey } = rowKeys(seq);
    // The run can end between the server's look at the run and at the messages. The chat then holds
    // the turn already, and the rows made for its frames would show it twice.
    const stored = event.type === "done" || event.type === "cancelled" ? event.userMessageId : null;
    const twice = stored !== null && this.state.messages.some((m) => m.key === stored);
    const messages = twice
      ? this.state.messages.filter((m) => m.key !== userKey && m.key !== replyKey)
      : this.state.messages;
    // A joined run brings its own question, in its first delta.
    const rows: readonly MessageItem[] =
      event.type !== "delta" || messages.some((m) => m.key === replyKey)
        ? messages
        : [
            ...messages,
            { key: userKey, role: "user", text: "", status: "complete", toolCalls: [] },
            { key: replyKey, role: "assistant", text: "", status: "streaming", toolCalls: [] },
          ];
    this.patch({
      messages: rows.map((m) => {
        if (m.key === userKey && event.type === "delta") return { ...m, text: run.question };
        if (m.key !== replyKey) return m;
        if (event.type === "delta") return { ...m, text: run.answer };
        if (event.type === "redact" && event.slot === 0 && !m.retracted) {
          return { ...m, text: run.answer };
        }
        if (event.type === "retract" && event.slot === 0) {
          return { ...m, text: "", toolCalls: [], retracted: true };
        }
        if (event.type === "tool_call") return { ...m, toolCalls: [...m.toolCalls, event.name] };
        if (event.type === "done" || event.type === "cancelled")
          return { ...m, status: "complete" };
        if (event.type === "failed") return { ...m, status: "failed" };
        return m;
      }),
      ...(event.type === "failed" ? { error: event.reason } : {}),
    });
  }

  /** Mirrors the run reducer's phase into the view state. */
  private sync(): void {
    const run = this.run;
    if (run === null || this.disposed) return;
    const phase = run.state.phase.kind;
    const failed = this.state.messages.some((m) => m.status === "failed");
    const streaming: StreamingStatus =
      phase === "streaming" || phase === "suspended" || phase === "reconnecting"
        ? phase
        : phase === "refetching"
          ? "refetching"
          : failed
            ? "failed"
            : "idle";
    if (phase === "finished") {
      const messages = this.state.messages.map((m) =>
        m.status === "streaming" ? { ...m, status: "complete" as const } : m,
      );
      this.patch({ streaming, stopping: false, messages });
      return;
    }
    if (streaming !== this.state.streaming) this.patch({ streaming });
  }
}
