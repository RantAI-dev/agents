//! One chat run streamed through the live API and driven by the `SseResumeController` reducer.
//!
//! The first connection is the `POST .../messages` stream, under a run id made here: Stop and the
//! reducer work before the first frame, and a repeated question is asked once. Backgrounding closes the socket and foregrounding reopens
//! `GET .../runs/{runId}/stream` with `Last-Event-ID`. Frames are de-duplicated by their
//! `{run_id}:{seq}` id, so a replay that overlaps what was already rendered never doubles text.

import {
  ApiRequestError,
  type ChatDetailDto,
  type ChatStreamEvent,
  type ChatStreamResult,
  REPLAY_LOST,
  newRunId,
} from "@rantai/api-client";
import {
  type AppStateStatus,
  type CursorStore,
  DEFAULT_TERMINAL_EVENTS,
  type RefetchReason,
  STREAM_GAP_EVENT,
  SseResumeController,
  type StreamEffectsAdapter,
  type StreamInput,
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
  /** Called after the connection or the run changed state. */
  readonly onState?: () => void;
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
  /** Nothing has come back yet, so the question itself may not have arrived. */
  private asking = false;

  constructor(config: ChatRunSessionConfig) {
    this.config = config;
    this.cursors = config.cursors ?? new MemoryCursorStore();
    const effects: StreamEffectsAdapter = {
      open: (runId, lastEventId) => this.open(runId, lastEventId),
      close: () => this.abortActive(),
      refetchMessages: (_runId, reason) => this.refetch(reason),
      // An unreachable server lets the run finish by itself, and its frames still arrive.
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

  /** The question as the server kept it, from the run's first delta. */
  get question(): string {
    return this.text.slice(0, this.echoLength ?? 0);
  }

  get answer(): string {
    return this.text.slice(this.echoLength ?? 0);
  }

  get currentRunId(): string | null {
    return this.runId;
  }

  /** Last non-abort error that ended the stream (auth, or a question that got no reply at all). */
  get error(): unknown {
    return this.failure;
  }

  /** Resolves when the connection that is currently open (if any) has ended. */
  idle(): Promise<void> {
    return this.connection;
  }

  /**
   * Starts the run with `POST /v1/chats/{id}/messages`; resolves when that connection ends.
   * `repeatOf` is the run id of an earlier attempt whose fate is unknown.
   */
  send(content: string, repeatOf?: string): Promise<void> {
    if (this.disposed) return Promise.reject(new StaleSessionError("run session was disposed"));
    const runId = repeatOf ?? newRunId();
    const ac = this.replaceActive();
    this.adopt(runId);
    this.asking = true;
    this.dispatch({ type: "start", runId, lastEventId: null });
    const done = this.config.api
      .sendMessageStream(this.config.chatId, content, runId, (e) => this.receive(e, ac), ac.signal)
      .then(
        (result) => this.ended(ac, result.outcome),
        (err: unknown) => {
          // The earlier attempt did arrive, only its answer got lost.
          const arrived = err instanceof ApiRequestError && err.status === 409;
          if (repeatOf === undefined || !arrived || ac !== this.active) return this.failed(ac, err);
          this.active = null;
          this.open(runId, null);
          return this.connection;
        },
      );
    this.connection = done;
    return done;
  }

  /** Follows a run that was already going on when its chat was opened, from its first frame. */
  join(runId: string): void {
    if (this.disposed) return;
    this.adopt(runId);
    this.dispatch({ type: "start", runId, lastEventId: null });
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
    if (!this.disposed) this.dispatch({ type: "app_state", status });
  }

  stop(): void {
    if (!this.disposed) this.dispatch({ type: "stop" });
  }

  /** Account/origin switch: closes the socket and ignores every later frame or timer. */
  dispose(): void {
    this.disposed = true;
    this.abortActive();
  }

  /** The view hears about a state only once the reducer has reached it. */
  private dispatch(input: StreamInput): void {
    this.controller.dispatch(input);
    this.config.onState?.();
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
    // The POST stream of this run is already open; the reducer is only catching up.
    if (this.active !== null && !this.active.signal.aborted && this.runId === runId) return;
    this.adopt(runId);
    this.asking = false;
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
    this.asking = false;
    if (event.type === "failed" && event.reason === REPLAY_LOST) {
      this.dispatch({ type: "event", id: null, event: STREAM_GAP_EVENT });
      return;
    }
    const cursor = parseEventId(event.id);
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
    this.dispatch({ type: "event", id: event.id, event: event.type });
  }

  private ended(ac: AbortController, outcome: ChatStreamResult["outcome"]): void {
    if (ac !== this.active) return;
    this.active = null;
    if (outcome === "incomplete" && !this.disposed) {
      this.dispatch({ type: "disconnected" });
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
    if (auth || this.asking) {
      this.failure = err;
      if (auth) this.dispose();
      return;
    }
    if (!this.disposed) this.dispatch({ type: "disconnected" });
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
