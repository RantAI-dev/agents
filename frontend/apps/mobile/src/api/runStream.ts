//! One chat run streamed through the live API and driven by the `SseResumeController` reducer.
//!
//! The first connection is the `POST .../messages` stream; once a frame reveals the run id the
//! reducer takes over, so backgrounding closes the socket and foregrounding reopens
//! `GET .../runs/{runId}/stream` with `Last-Event-ID`. Frames are de-duplicated by their
//! `{run_id}:{seq}` id, so a replay that overlaps what was already rendered never doubles text.

import {
  ApiRequestError,
  type ChatDetailDto,
  type ChatStreamEvent,
  type ChatStreamResult,
} from "@rantai/api-client";
import {
  type AppStateStatus,
  type CursorStore,
  DEFAULT_TERMINAL_EVENTS,
  type RefetchReason,
  SseResumeController,
  type StreamEffectsAdapter,
  type StreamState,
} from "../stream/sseResume";
import { type ChatEventHandler, type MobileApi, StaleSessionError } from "./mobileApi";

export const RUN_TERMINAL_EVENTS: readonly string[] = Object.freeze([
  ...DEFAULT_TERMINAL_EVENTS,
  "cancelled",
  "failed",
]);

export type SetTimer = (callback: () => void, delayMs: number) => () => void;

export interface ChatRunSessionConfig {
  readonly api: MobileApi;
  readonly chatId: string;
  /** Receives each frame exactly once, in order, across every reconnect. */
  readonly onEvent: ChatEventHandler;
  /** Called after a `stream_gap` / grace expiry with the persisted chat (null if it failed). */
  readonly onRefetch?: (chat: ChatDetailDto | null, reason: RefetchReason) => void;
  readonly cursors?: CursorStore;
  readonly now?: () => number;
  readonly graceWindowMs?: number;
  readonly setTimer?: SetTimer;
}

export interface EventCursor {
  readonly runId: string;
  readonly seq: number;
}

/** Parses the server's canonical `{run_id}:{seq}` event id. */
export function parseEventId(id: string | null): EventCursor | null {
  if (id === null) return null;
  const colon = id.lastIndexOf(":");
  if (colon <= 0) return null;
  const seq = Number(id.slice(colon + 1));
  if (!Number.isSafeInteger(seq) || seq < 0) return null;
  return { runId: id.slice(0, colon), seq };
}

export class MemoryCursorStore implements CursorStore {
  readonly items = new Map<string, string>();
  async get(runId: string): Promise<string | null> {
    return this.items.get(runId) ?? null;
  }
  async set(runId: string, lastEventId: string): Promise<void> {
    this.items.set(runId, lastEventId);
  }
  async delete(runId: string): Promise<void> {
    this.items.delete(runId);
  }
}

const defaultSetTimer: SetTimer = (callback, delayMs) => {
  const handle = setTimeout(callback, delayMs);
  return () => clearTimeout(handle);
};

export class ChatRunSession {
  readonly controller: SseResumeController;
  private readonly config: ChatRunSessionConfig;
  private readonly cursors: CursorStore;
  private active: AbortController | null = null;
  private connection: Promise<void> = Promise.resolve();
  private runId: string | null = null;
  private lastSeq = -1;
  private text = "";
  /** Length of the run's first delta, the server's echo of the user turn; redact offsets skip it. */
  private echoLength: number | null = null;
  private withdrawn = false;
  private disposed = false;
  private failure: unknown = null;

  constructor(config: ChatRunSessionConfig) {
    this.config = config;
    this.cursors = config.cursors ?? new MemoryCursorStore();
    const effects: StreamEffectsAdapter = {
      open: (runId, lastEventId) => this.open(runId, lastEventId),
      close: () => this.abortActive(),
      refetchMessages: (_runId, reason) => this.refetch(reason),
      // The thread already shows the Stop; an unreachable server lets the run finish by itself.
      cancelRun: (runId) => config.api.cancelRun(config.chatId, runId).catch(() => undefined),
      setTimer: config.setTimer ?? defaultSetTimer,
    };
    this.controller = new SseResumeController({
      cursors: this.cursors,
      effects,
      terminalEvents: RUN_TERMINAL_EVENTS,
      ...(config.now !== undefined ? { now: config.now } : {}),
      ...(config.graceWindowMs !== undefined ? { graceWindowMs: config.graceWindowMs } : {}),
    });
  }

  get state(): StreamState {
    return this.controller.state;
  }

  /** Concatenated `delta` text received so far, without duplicates. */
  get transcript(): string {
    return this.text;
  }

  get currentRunId(): string | null {
    return this.runId;
  }

  /** Last non-abort error that ended the stream (auth, network before the run id was known). */
  get error(): unknown {
    return this.failure;
  }

  /** Resolves when the connection that is currently open (if any) has ended. */
  idle(): Promise<void> {
    return this.connection;
  }

  /** Starts the run with `POST /v1/chats/{id}/messages`; resolves when that connection ends. */
  send(content: string): Promise<void> {
    if (this.disposed) return Promise.reject(new StaleSessionError("run session was disposed"));
    const ac = this.replaceActive();
    const done = this.config.api
      .sendMessageStream(this.config.chatId, content, (e) => this.receive(e, ac), ac.signal)
      .then(
        (result) => this.ended(ac, result.outcome),
        (err: unknown) => this.failed(ac, err),
      );
    this.connection = done;
    return done;
  }

  /** Cold-start resume of a run whose cursor was persisted before the app was killed. */
  async resume(runId: string): Promise<void> {
    if (this.disposed) throw new StaleSessionError("run session was disposed");
    this.adopt(runId);
    const cursor = parseEventId(await this.cursors.get(runId));
    if (cursor !== null && cursor.runId === runId) this.lastSeq = cursor.seq;
    await this.controller.start(runId);
  }

  appState(status: AppStateStatus): void {
    if (!this.disposed) this.controller.dispatch({ type: "app_state", status });
  }

  stop(): void {
    if (!this.disposed) this.controller.dispatch({ type: "stop" });
  }

  /** Account/origin switch: closes the socket and ignores every later frame or timer. */
  dispose(): void {
    this.disposed = true;
    this.abortActive();
  }

  private adopt(runId: string): void {
    if (this.runId === runId) return;
    this.runId = runId;
    this.lastSeq = -1;
  }

  private replaceActive(): AbortController {
    this.active?.abort();
    const ac = new AbortController();
    this.active = ac;
    return ac;
  }

  private abortActive(): void {
    this.active?.abort();
    this.active = null;
  }

  private open(runId: string, lastEventId: string | null): void {
    if (this.disposed) return;
    // The POST stream that revealed this run id is still live; the reducer is only catching up.
    if (this.active !== null && !this.active.signal.aborted && this.runId === runId) return;
    this.adopt(runId);
    const ac = this.replaceActive();
    this.connection = this.config.api
      .resumeRunStream(
        this.config.chatId,
        runId,
        lastEventId,
        (e) => this.receive(e, ac),
        ac.signal,
      )
      .then(
        (result) => this.ended(ac, result.outcome),
        (err: unknown) => this.failed(ac, err),
      );
  }

  private receive(event: ChatStreamEvent, ac: AbortController): void {
    if (this.disposed || ac !== this.active) return;
    const cursor = parseEventId(event.id);
    if (cursor !== null && this.runId === null) {
      this.adopt(cursor.runId);
      this.controller.dispatch({ type: "start", runId: cursor.runId, lastEventId: null });
    }
    if (cursor !== null) {
      if (cursor.runId !== this.runId || cursor.seq <= this.lastSeq) return;
      this.lastSeq = cursor.seq;
    }
    if (event.type === "delta" && !this.withdrawn) {
      if (this.echoLength === null) this.echoLength = event.text.length;
      this.text += event.text;
    }
    // Guardrails: slot 0 is the answer; tie answers (slot 1) are not shown on mobile yet.
    if (event.type === "retract" && event.slot === 0) {
      this.withdrawn = true;
      this.text = this.text.slice(0, this.echoLength ?? 0);
    }
    if (event.type === "redact" && event.slot === 0 && !this.withdrawn) {
      const base = this.echoLength ?? 0;
      const from = base + event.start;
      const to = base + event.end;
      if (to <= this.text.length) {
        this.text = `${this.text.slice(0, from)}[${event.label || "REDACTED"}]${this.text.slice(to)}`;
      }
    }
    this.config.onEvent(event);
    this.controller.dispatch({ type: "event", id: event.id, event: event.type });
  }

  private ended(ac: AbortController, outcome: ChatStreamResult["outcome"]): void {
    if (ac !== this.active) return;
    this.active = null;
    if (outcome === "incomplete" && !this.disposed) {
      this.controller.dispatch({ type: "disconnected" });
    }
  }

  private failed(ac: AbortController, err: unknown): void {
    if (ac !== this.active) return;
    this.active = null;
    if (err instanceof StaleSessionError) {
      this.disposed = true;
      return;
    }
    if (err instanceof Error && err.name === "AbortError") return;
    const auth = err instanceof ApiRequestError && err.isUnauthenticated;
    if (auth || this.runId === null) {
      this.failure = err;
      if (auth) this.dispose();
      return;
    }
    if (!this.disposed) this.controller.dispatch({ type: "disconnected" });
  }

  private async refetch(reason: RefetchReason): Promise<void> {
    let chat: ChatDetailDto | null = null;
    try {
      chat = await this.config.api.getChat(this.config.chatId);
    } catch {
      chat = null;
    }
    if (!this.disposed) this.config.onRefetch?.(chat, reason);
  }
}
