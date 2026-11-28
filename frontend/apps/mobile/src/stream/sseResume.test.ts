import { describe, expect, test } from "bun:test";
import {
  type CursorStore,
  INITIAL_STREAM_STATE,
  MAX_RECONNECT_ATTEMPTS,
  type RefetchReason,
  SseParser,
  SseResumeController,
  type StreamEffectsAdapter,
  type StreamInput,
  type StreamState,
  transition,
} from "./sseResume";

const RUN = "0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

function run(inputs: Array<[StreamInput, number]>): { state: StreamState; effects: string[] } {
  let state = INITIAL_STREAM_STATE;
  const effects: string[] = [];
  for (const [input, nowMs] of inputs) {
    const result = transition(state, input, { nowMs, graceWindowMs: 90_000 });
    state = result.state;
    for (const e of result.effects) {
      if (e.type === "open_stream") effects.push(`open:${e.lastEventId ?? "-"}`);
      else if (e.type === "persist_cursor") effects.push(`persist:${e.lastEventId}`);
      else if (e.type === "refetch_messages") effects.push(`refetch:${e.reason}`);
      else effects.push(e.type);
    }
  }
  return { state, effects };
}

describe("transition", () => {
  test("background closes the socket and active resumes with Last-Event-ID", () => {
    const { state, effects } = run([
      [{ type: "start", runId: RUN }, 0],
      [{ type: "event", id: "1-0", event: "delta" }, 10],
      [{ type: "event", id: "2-0", event: "delta" }, 20],
      [{ type: "app_state", status: "background" }, 1_000],
      [{ type: "event", id: "3-0", event: "delta" }, 1_001],
      [{ type: "app_state", status: "active" }, 60_000],
    ]);
    expect(effects).toEqual(["open:-", "persist:1-0", "persist:2-0", "close_stream", "open:2-0"]);
    expect(state.phase.kind).toBe("streaming");
    expect(state.lastEventId).toBe("2-0");
  });

  test("returning after the grace window refetches persisted messages", () => {
    const { state, effects } = run([
      [{ type: "start", runId: RUN }, 0],
      [{ type: "event", id: "1-0", event: "delta" }, 10],
      [{ type: "app_state", status: "background" }, 1_000],
      [{ type: "app_state", status: "active" }, 1_000 + 90_001],
    ]);
    expect(effects.slice(-3)).toEqual(["close_stream", "clear_cursor", "refetch:grace_expired"]);
    expect(state.phase).toEqual({ kind: "refetching", reason: "grace_expired" });
    expect(state.lastEventId).toBeNull();
  });

  test("stream_gap drops the cursor and refetches", () => {
    const { state, effects } = run([
      [{ type: "start", runId: RUN, lastEventId: "5-0" }, 0],
      [{ type: "event", id: null, event: "stream_gap" }, 10],
      [{ type: "event", id: "9-0", event: "delta" }, 20],
    ]);
    expect(effects).toEqual(["open:5-0", "close_stream", "clear_cursor", "refetch:stream_gap"]);
    expect(state.lastEventId).toBeNull();
    expect(transition(state, { type: "refetched" }, { nowMs: 30 }).state.phase.kind).toBe(
      "finished",
    );
  });

  test("explicit stop cancels immediately", () => {
    const { state, effects } = run([
      [{ type: "start", runId: RUN }, 0],
      [{ type: "app_state", status: "background" }, 10],
      [{ type: "stop" }, 20],
    ]);
    expect(effects).toEqual([
      "open:-",
      "close_stream",
      "close_stream",
      "cancel_run",
      "clear_cursor",
    ]);
    expect(state.phase.kind).toBe("cancelled");
  });

  test("terminal event finishes and clears the cursor", () => {
    const { state, effects } = run([
      [{ type: "start", runId: RUN }, 0],
      [{ type: "event", id: "1-0", event: "done" }, 10],
      [{ type: "app_state", status: "background" }, 20],
    ]);
    expect(effects).toEqual(["open:-", "close_stream", "clear_cursor"]);
    expect(state.phase.kind).toBe("finished");
  });

  test("network drops back off, then give up and refetch", () => {
    const inputs: Array<[StreamInput, number]> = [[{ type: "start", runId: RUN }, 0]];
    for (let i = 0; i <= MAX_RECONNECT_ATTEMPTS; i += 1) inputs.push([{ type: "disconnected" }, i]);
    const { state, effects } = run(inputs);
    expect(effects.filter((e) => e === "schedule_reconnect")).toHaveLength(MAX_RECONNECT_ATTEMPTS);
    expect(effects.at(-1)).toBe("refetch:reconnect_exhausted");
    expect(state.phase.kind).toBe("refetching");
  });
});

describe("SseResumeController", () => {
  test("persists cursors and resumes after a cold start", async () => {
    const cursors = new Map<string, string>();
    const cursorStore: CursorStore = {
      get: async (id) => cursors.get(id) ?? null,
      set: async (id, v) => {
        cursors.set(id, v);
      },
      delete: async (id) => {
        cursors.delete(id);
      },
    };
    const opened: Array<string | null> = [];
    const refetched: RefetchReason[] = [];
    const effects: StreamEffectsAdapter = {
      open: (_id, last) => opened.push(last),
      close: () => undefined,
      refetchMessages: async (_id, reason) => {
        refetched.push(reason);
      },
      cancelRun: async () => undefined,
      setTimer: () => () => undefined,
    };

    const first = new SseResumeController({ cursors: cursorStore, effects });
    await first.start(RUN);
    first.dispatch({ type: "event", id: "7-0", event: "delta" });
    await first.settled();
    expect(cursors.get(RUN)).toBe("7-0");

    // Process killed while backgrounded; a new controller resumes from storage.
    const second = new SseResumeController({ cursors: cursorStore, effects });
    await second.start(RUN);
    expect(opened).toEqual([null, "7-0"]);

    second.dispatch({ type: "event", id: null, event: "stream_gap" });
    await second.settled();
    expect(refetched).toEqual(["stream_gap"]);
    expect(cursors.has(RUN)).toBe(false);
    expect(second.state.phase.kind).toBe("finished");
  });
});

describe("SseParser", () => {
  test("parses chunked frames with carried-forward ids", () => {
    const parser = new SseParser();
    expect(parser.push("id: 1-0\nevent: delta\nda")).toEqual([]);
    expect(parser.push("ta: hel\ndata: lo\n\n: keepalive\n\nevent: delta\r")).toEqual([
      { id: "1-0", event: "delta", data: "hel\nlo" },
    ]);
    expect(parser.push("\ndata: x\r\n\r\n")).toEqual([{ id: "1-0", event: "delta", data: "x" }]);
    expect(parser.push("event: stream_gap\ndata: {}\n\n")).toEqual([
      { id: "1-0", event: "stream_gap", data: "{}" },
    ]);
  });
});
