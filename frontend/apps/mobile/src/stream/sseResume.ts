//! Chat run stream lifecycle across mobile backgrounding.
//!
//! The server keeps a foreground run alive for a 60–120s disconnect grace window (Redis Stream
//! TTL/MAXLEN). The app closes its socket on `background`, and on `active` reconnects with
//! `Last-Event-ID`. A trimmed stream answers with `stream_gap`, which means "events were lost":
//! the client drops the cursor and refetches the persisted messages instead of guessing.
//!
//! `transition` is a pure reducer; `SseResumeController` executes its effects through adapters.

export type AppStateStatus = "active" | "background" | "inactive";

export const STREAM_GAP_EVENT = "stream_gap";
export const DEFAULT_TERMINAL_EVENTS: readonly string[] = Object.freeze(["done"]);
export const DEFAULT_GRACE_WINDOW_MS = 90 * 1000;
export const MAX_RECONNECT_ATTEMPTS = 5;

export type RefetchReason = "stream_gap" | "grace_expired" | "reconnect_exhausted";

export type StreamPhase =
  | { readonly kind: "idle" }
  | { readonly kind: "streaming"; readonly attempt: number }
  | { readonly kind: "suspended"; readonly sinceMs: number }
  | { readonly kind: "reconnecting"; readonly attempt: number }
  | { readonly kind: "refetching"; readonly reason: RefetchReason }
  | { readonly kind: "finished" }
  | { readonly kind: "cancelled" };

export interface StreamState {
  readonly runId: string | null;
  readonly lastEventId: string | null;
  readonly phase: StreamPhase;
}

export type StreamInput =
  | { readonly type: "start"; readonly runId: string; readonly lastEventId?: string | null }
  | { readonly type: "app_state"; readonly status: AppStateStatus }
  | { readonly type: "event"; readonly id: string | null; readonly event: string }
  | { readonly type: "disconnected" }
  | { readonly type: "stop" }
  | { readonly type: "refetched" };

export type StreamEffect =
  | { readonly type: "open_stream"; readonly runId: string; readonly lastEventId: string | null }
  | { readonly type: "close_stream" }
  | { readonly type: "schedule_reconnect"; readonly delayMs: number }
  | { readonly type: "persist_cursor"; readonly runId: string; readonly lastEventId: string }
  | { readonly type: "clear_cursor"; readonly runId: string }
  | { readonly type: "refetch_messages"; readonly runId: string; readonly reason: RefetchReason }
  | { readonly type: "cancel_run"; readonly runId: string };

export interface TransitionOptions {
  readonly nowMs: number;
  readonly graceWindowMs?: number;
  readonly terminalEvents?: readonly string[];
}

export interface Transition {
  readonly state: StreamState;
  readonly effects: readonly StreamEffect[];
}

export const INITIAL_STREAM_STATE: StreamState = Object.freeze({
  runId: null,
  lastEventId: null,
  phase: Object.freeze({ kind: "idle" }),
});

export function reconnectDelayMs(attempt: number): number {
  return Math.min(500 * 2 ** Math.max(0, attempt - 1), 8000);
}

const isLive = (phase: StreamPhase): boolean =>
  phase.kind === "streaming" || phase.kind === "reconnecting" || phase.kind === "suspended";

function same(state: StreamState): Transition {
  return { state, effects: [] };
}

function refetch(state: StreamState, runId: string, reason: RefetchReason): Transition {
  return {
    state: { runId, lastEventId: null, phase: { kind: "refetching", reason } },
    effects: [
      { type: "close_stream" },
      { type: "clear_cursor", runId },
      { type: "refetch_messages", runId, reason },
    ],
  };
}

export function transition(
  state: StreamState,
  input: StreamInput,
  options: TransitionOptions,
): Transition {
  const runId = state.runId;
  switch (input.type) {
    case "start": {
      const lastEventId = input.lastEventId ?? null;
      return {
        state: { runId: input.runId, lastEventId, phase: { kind: "streaming", attempt: 0 } },
        effects: [{ type: "open_stream", runId: input.runId, lastEventId }],
      };
    }
    case "app_state": {
      if (runId === null) return same(state);
      if (input.status !== "active") {
        if (state.phase.kind !== "streaming" && state.phase.kind !== "reconnecting") {
          return same(state);
        }
        return {
          state: { ...state, phase: { kind: "suspended", sinceMs: options.nowMs } },
          effects: [{ type: "close_stream" }],
        };
      }
      if (state.phase.kind !== "suspended") return same(state);
      const grace = options.graceWindowMs ?? DEFAULT_GRACE_WINDOW_MS;
      if (options.nowMs - state.phase.sinceMs > grace) {
        return refetch(state, runId, "grace_expired");
      }
      return {
        state: { ...state, phase: { kind: "streaming", attempt: 0 } },
        effects: [{ type: "open_stream", runId, lastEventId: state.lastEventId }],
      };
    }
    case "event": {
      if (runId === null || !isLive(state.phase) || state.phase.kind === "suspended") {
        return same(state);
      }
      if (input.event === STREAM_GAP_EVENT) return refetch(state, runId, "stream_gap");
      const terminal = (options.terminalEvents ?? DEFAULT_TERMINAL_EVENTS).includes(input.event);
      if (terminal) {
        return {
          state: { runId, lastEventId: null, phase: { kind: "finished" } },
          effects: [{ type: "close_stream" }, { type: "clear_cursor", runId }],
        };
      }
      const phase: StreamPhase = { kind: "streaming", attempt: 0 };
      if (input.id === null || input.id === state.lastEventId) return same({ ...state, phase });
      return {
        state: { runId, lastEventId: input.id, phase },
        effects: [{ type: "persist_cursor", runId, lastEventId: input.id }],
      };
    }
    case "disconnected": {
      if (runId === null) return same(state);
      if (state.phase.kind !== "streaming" && state.phase.kind !== "reconnecting") {
        return same(state);
      }
      const attempt = state.phase.attempt + 1;
      if (attempt > MAX_RECONNECT_ATTEMPTS) return refetch(state, runId, "reconnect_exhausted");
      return {
        state: { ...state, phase: { kind: "reconnecting", attempt } },
        effects: [{ type: "schedule_reconnect", delayMs: reconnectDelayMs(attempt) }],
      };
    }
    case "stop": {
      if (runId === null || !isLive(state.phase)) return same(state);
      return {
        state: { runId, lastEventId: null, phase: { kind: "cancelled" } },
        effects: [
          { type: "close_stream" },
          { type: "cancel_run", runId },
          { type: "clear_cursor", runId },
        ],
      };
    }
    case "refetched": {
      if (state.phase.kind !== "refetching") return same(state);
      return same({ ...state, phase: { kind: "finished" } });
    }
  }
}

/** Not secret: a plain key-value store (e.g. AsyncStorage / MMKV), keyed by run ID. */
export interface CursorStore {
  get(runId: string): Promise<string | null>;
  set(runId: string, lastEventId: string): Promise<void>;
  delete(runId: string): Promise<void>;
}

export interface StreamEffectsAdapter {
  /** Opens `GET .../runs/{runId}/events` via `expo/fetch`, sending `Last-Event-ID` when set. */
  open(runId: string, lastEventId: string | null): void;
  close(): void;
  refetchMessages(runId: string, reason: RefetchReason): Promise<void>;
  cancelRun(runId: string): Promise<void>;
  setTimer(callback: () => void, delayMs: number): () => void;
}

export interface SseResumeControllerConfig {
  readonly cursors: CursorStore;
  readonly effects: StreamEffectsAdapter;
  readonly now?: () => number;
  readonly graceWindowMs?: number;
  readonly terminalEvents?: readonly string[];
}

export class SseResumeController {
  private current: StreamState = INITIAL_STREAM_STATE;
  private cancelTimer: (() => void) | null = null;
  private pending: Promise<void> = Promise.resolve();

  constructor(private readonly config: SseResumeControllerConfig) {}

  get state(): StreamState {
    return this.current;
  }

  /** Resumes from a persisted cursor after a cold start, if one exists for this run. */
  async start(runId: string): Promise<void> {
    const lastEventId = await this.config.cursors.get(runId);
    this.dispatch({ type: "start", runId, lastEventId });
  }

  dispatch(input: StreamInput): void {
    const result = transition(this.current, input, {
      nowMs: (this.config.now ?? Date.now)(),
      ...(this.config.graceWindowMs !== undefined
        ? { graceWindowMs: this.config.graceWindowMs }
        : {}),
      ...(this.config.terminalEvents !== undefined
        ? { terminalEvents: this.config.terminalEvents }
        : {}),
    });
    this.current = result.state;
    for (const effect of result.effects) this.run(effect);
  }

  /** Resolves once every async effect dispatched so far has settled. */
  settled(): Promise<void> {
    return this.pending;
  }

  private chain(task: () => Promise<void>): void {
    this.pending = this.pending.then(task, task);
  }

  private run(effect: StreamEffect): void {
    const { effects, cursors } = this.config;
    switch (effect.type) {
      case "open_stream":
        this.clearTimer();
        effects.open(effect.runId, effect.lastEventId);
        return;
      case "close_stream":
        this.clearTimer();
        effects.close();
        return;
      case "schedule_reconnect":
        this.clearTimer();
        this.cancelTimer = effects.setTimer(() => {
          this.cancelTimer = null;
          const { runId, lastEventId, phase } = this.current;
          if (runId !== null && phase.kind === "reconnecting") effects.open(runId, lastEventId);
        }, effect.delayMs);
        return;
      case "persist_cursor":
        this.chain(() => cursors.set(effect.runId, effect.lastEventId));
        return;
      case "clear_cursor":
        this.chain(() => cursors.delete(effect.runId));
        return;
      case "refetch_messages":
        this.chain(async () => {
          await effects.refetchMessages(effect.runId, effect.reason);
          this.dispatch({ type: "refetched" });
        });
        return;
      case "cancel_run":
        this.chain(() => effects.cancelRun(effect.runId));
        return;
    }
  }

  private clearTimer(): void {
    this.cancelTimer?.();
    this.cancelTimer = null;
  }
}

export interface SseMessage {
  readonly id: string | null;
  readonly event: string;
  readonly data: string;
}

/**
 * Incremental `text/event-stream` parser for `expo/fetch` body chunks (no `EventSource` on
 * React Native). `id` carries forward per the SSE spec so every message has a resumable cursor.
 */
export class SseParser {
  private buffer = "";
  private lastId: string | null = null;
  private event = "";
  private data: string[] = [];

  push(chunk: string): SseMessage[] {
    this.buffer += chunk;
    const out: SseMessage[] = [];
    let newline = this.buffer.search(/\r\n|\r|\n/);
    while (newline !== -1) {
      // A trailing CR may be the first half of a CRLF split across chunks.
      if (newline === this.buffer.length - 1 && this.buffer.charAt(newline) === "\r") break;
      const line = this.buffer.slice(0, newline);
      const width = this.buffer.startsWith("\r\n", newline) ? 2 : 1;
      this.buffer = this.buffer.slice(newline + width);
      const message = this.line(line);
      if (message !== null) out.push(message);
      newline = this.buffer.search(/\r\n|\r|\n/);
    }
    return out;
  }

  private line(line: string): SseMessage | null {
    if (line === "") {
      if (this.data.length === 0 && this.event === "") return null;
      const message = {
        id: this.lastId,
        event: this.event || "message",
        data: this.data.join("\n"),
      };
      this.event = "";
      this.data = [];
      return message;
    }
    if (line.startsWith(":")) return null;
    const colon = line.indexOf(":");
    const field = colon === -1 ? line : line.slice(0, colon);
    let value = colon === -1 ? "" : line.slice(colon + 1);
    if (value.startsWith(" ")) value = value.slice(1);
    if (field === "event") this.event = value;
    else if (field === "data") this.data.push(value);
    else if (field === "id" && !value.includes("\0")) this.lastId = value;
    return null;
  }
}
