// A turn belongs to the server: Stop has to end it there, and a lost connection must not.
import { describe, expect, test } from "bun:test";
import { ApiRequestError, type ChatDetailDto, newRunId } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json, mockApi, sse } from "../../lib/testing";
import { ChatThreadView } from "./ChatThreadView";
import { type RunEnd, cancelRun, followRun } from "./chatRun";
import {
  type ChatThread,
  STOP_FAILED,
  STREAM_LOST,
  type ThreadAction,
  emptyThread,
  threadFromDetail,
  threadReducer,
} from "./chatThread";
import { LEFT_CHAT, SIGNED_OUT, rejoinChatRun, runChatTurn } from "./chatTurn";

const CHAT = "0193b5c2-0000-7000-8000-0000000000d1";
const RUN = "0193b5c2-0000-7000-8000-0000000000f1";
const T = "2026-12-12T08:30:00.000Z";
const TURN = { chatId: CHAT, incognito: false, text: "hi", model: "auto" };

const delta = (seq: number, text: string) =>
  `id: ${RUN}:${seq}\nevent: delta\ndata: ${JSON.stringify({ text })}\n\n`;
const DONE = "event: done\ndata: {}\n\n";
const NO_IDS = { id: null, userMessageId: null, assistantMessageId: null };
const CANCELLED = "event: cancelled\ndata: {}\n\n";

function detail(
  messages: { role: string; content: string; isStopped?: boolean; finishOutcome?: string }[],
  activeRunId: string | null = null,
): ChatDetailDto {
  return {
    session: {
      id: CHAT,
      title: "hi",
      isIncognito: false,
      routingMode: "auto",
      createdAt: T,
      updatedAt: T,
      projectId: null,
      expiresAt: null,
    },
    messages: messages.map((m, i) => ({
      id: `m${i + 1}`,
      seq: i + 1,
      excludeFromMemory: false,
      status: "active",
      createdAt: T,
      ...m,
    })),
    activeRunId,
  };
}

function thread() {
  let state: ChatThread = emptyThread();
  const actions: ThreadAction["type"][] = [];
  return {
    actions,
    dispatch: (action: ThreadAction) => {
      actions.push(action.type);
      state = threadReducer(state, action);
    },
    current: () => state,
    lines: () =>
      state.messages.map((m) => `${m.role}: ${m.content}${m.stopped ? " (stopped)" : ""}`),
  };
}

/** A stream the test feeds by hand. */
function handFed() {
  const enc = new TextEncoder();
  let ctl: ReadableStreamDefaultController<Uint8Array> | null = null;
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      ctl = c;
    },
  });
  return {
    response: () => new Response(body, { headers: { "Content-Type": "text/event-stream" } }),
    push: (text: string) => ctl?.enqueue(enc.encode(text)),
    end: () => ctl?.close(),
  };
}

async function until(check: () => boolean) {
  for (let i = 0; i < 200 && !check(); i++) await new Promise((r) => setTimeout(r, 2));
  expect(check()).toBe(true);
}

/** Runs `act` with the fifteen-second waits cut to a moment. */
async function withShortWaits(act: () => Promise<void>) {
  const real = globalThis.setTimeout;
  const soon = (run: () => void, ms?: number) => real(run, ms === 15_000 ? 20 : ms);
  globalThis.setTimeout = soon as typeof setTimeout;
  try {
    await act();
  } finally {
    globalThis.setTimeout = real;
  }
}

const isAsk = (r: SeenRequest) => r.path.endsWith("/messages");
const isCancel = (r: SeenRequest) => r.path.endsWith("/cancel");
const isStream = (r: SeenRequest) => r.path.endsWith("/stream");
const refused = (code: string, status: number) => errorEnvelope(status, code, "No.");

/** Follows a run whose connections answer in the order given. */
async function follow(answers: (() => Response)[], asks = true) {
  const { api, seen } = mockApi(() => {
    const next = answers.shift();
    if (!next) throw new TypeError("offline");
    return next();
  });
  const texts: string[] = [];
  const links: boolean[] = [];
  const waits: number[] = [];
  let end: RunEnd | unknown;
  try {
    end = await followRun({
      api,
      chatId: CHAT,
      runId: RUN,
      ...(asks
        ? { ask: (on, signal) => api.sendChatMessageStream(CHAT, { content: "hi" }, on, signal) }
        : {}),
      onEvent: (e) => {
        if (e.type === "delta") texts.push(e.text);
      },
      onLink: (up) => links.push(up),
      wait: async (ms) => {
        waits.push(ms);
      },
    });
  } catch (err) {
    end = err;
  }
  return { end, texts, links, waits, seen };
}
const offline = () => {
  throw new TypeError("offline");
};

describe("following a run", () => {
  test("a cut stream goes on from its last frame, without asking again", async () => {
    const r = await follow([
      () => sse([delta(1, "hi"), delta(2, "Half ")]),
      offline,
      () => sse([delta(3, "an answer"), DONE]),
    ]);
    expect(r.end).toBe("done");
    expect(r.texts).toEqual(["hi", "Half ", "an answer"]);
    expect(r.seen.map((s) => s.method)).toEqual(["POST", "GET", "GET"]);
    expect(r.seen[2]?.headers.get("Last-Event-ID")).toBe(`${RUN}:2`);
    expect(r.links).toEqual([false, true]);
    expect(r.waits).toEqual([500, 1000]);
  });

  test("a question whose answer got lost is repeated, and 409 says it had arrived", async () => {
    const r = await follow([
      offline,
      () => refused("conflict", 409),
      () => sse([delta(1, "hi"), DONE]),
    ]);
    expect(r.end).toBe("done");
    expect(r.seen.map((s) => s.method)).toEqual(["POST", "POST", "GET"]);
    expect(r.seen[2]?.headers.get("Last-Event-ID")).toBeNull();
  });

  test("every attempt of one turn names the same run", async () => {
    const answers = [
      offline,
      () => refused("conflict", 409),
      () => sse([delta(1, "hi"), delta(2, "Yes"), DONE]),
    ];
    const { api, seen } = mockApi(() => (answers.shift() ?? offline)());
    const t = thread();
    await runChatTurn(api, TURN, t.dispatch);
    expect(t.lines()).toEqual(["user: hi", "assistant: Yes"]);
    const [first, again, replay] = seen;
    const { runId } = first?.body as { runId: string };
    expect(runId).toBeTruthy();
    expect((again?.body as { runId: string }).runId).toBe(runId);
    expect(replay?.path).toBe(`/v1/chats/${CHAT}/runs/${runId}/stream`);
  });

  test("offline from the start reports the network after a short while", async () => {
    const r = await follow([]);
    expect(r.end).toBeInstanceOf(ApiRequestError);
    expect(r.seen).toHaveLength(3);
  });

  test("a refusal is not retried", async () => {
    const r = await follow([() => refused("invalid_request", 400)]);
    expect((r.end as ApiRequestError).status).toBe(400);
    expect(r.seen).toHaveLength(1);
  });

  test("a run that is over, or stays out of reach, is left to the stored chat", async () => {
    expect((await follow([() => refused("not_found", 404)], false)).end).toBe("gone");
    const away = await follow([], false);
    expect(away.end).toBe("gone");
    expect(away.seen).toHaveLength(8);
  });

  test("Stop is repeated until the server answers, but not when it says no", async () => {
    let calls = 0;
    const flaky = mockApi(() => {
      calls += 1;
      if (calls < 3) throw new TypeError("offline");
      return json({ id: RUN, status: "cancelled" });
    });
    const now = async () => undefined;
    expect(await cancelRun(flaky.api, CHAT, RUN, now)).toBe("cancelled");
    const gone = mockApi(() => refused("not_found", 404));
    expect(await cancelRun(gone.api, CHAT, RUN, now)).toBeNull();
    expect(gone.seen).toHaveLength(1);
  });

  test("run ids are UUID v7 in order of time", () => {
    const early = newRunId(1_700_000_000_000);
    const late = newRunId(1_800_000_000_000);
    for (const id of [early, late]) {
      expect(id).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    }
    expect(early.slice(0, 13)).toBe("018bcfe5-6800");
    expect(early < late).toBe(true);
  });
});

describe("Stop", () => {
  function running(cancelAnswer: () => Response, stored: ChatDetailDto | "silent" = detail([])) {
    const stream = handFed();
    const server = mockApi((req) => {
      if (isAsk(req)) return stream.response();
      if (isCancel(req)) return cancelAnswer();
      return stored === "silent" ? new Promise<Response>(() => undefined) : json(stored);
    });
    const t = thread();
    const stop = new AbortController();
    const turn = runChatTurn(server.api, TURN, t.dispatch, stop.signal);
    return { ...server, stream, t, stop, turn };
  }

  test("ends the run, and the answer settles only after the server's last corrections", async () => {
    const r = running(() => json({ id: RUN, status: "cancelled" }));
    r.stream.push(delta(1, "hi") + delta(2, "Half 08"));
    await until(() => r.t.lines().at(-1) === "assistant: Half 08");
    r.stop.abort();
    await until(() => r.seen.some(isCancel));
    expect(r.t.current().stopping).toBe(true);
    // Still provisional, so nothing may save or copy it as a finished answer.
    expect(r.t.current().messages.at(-1)?.status).toBe("streaming");
    expect(renderToStaticMarkup(<ChatThreadView thread={r.t.current()} />)).toContain("Stopping…");
    const asked = r.seen.find(isAsk)?.body as { runId: string };
    expect(r.seen.filter(isCancel).map((s) => s.path)).toEqual([
      `/v1/chats/${CHAT}/runs/${asked.runId}/cancel`,
    ]);

    // The masked span reaches into text that arrived after the Stop.
    r.stream.push(
      `${delta(3, "12")}id: ${RUN}:4\nevent: redact\ndata: {"start":5,"end":9,"label":"PHONE","slot":0}\n\n${CANCELLED}`,
    );
    r.stream.end();
    await r.turn;
    expect(r.t.lines()).toEqual(["user: hi", "assistant: Half [PHONE] (stopped)"]);
    expect(r.t.current()).toMatchObject({ streaming: false, stopping: false, error: null });
  });

  test("a withdrawal that comes after the Stop still removes the text", async () => {
    const r = running(() => json({ id: RUN, status: "cancelled" }));
    r.stream.push(delta(1, "hi") + delta(2, "Secret"));
    await until(() => r.t.lines().at(-1) === "assistant: Secret");
    r.stop.abort();
    r.stream.push(
      `id: ${RUN}:3\nevent: retract\ndata: {"reason_code":"policy","slot":0}\n\n${CANCELLED}`,
    );
    r.stream.end();
    await r.turn;
    expect(r.t.lines().join()).not.toContain("Secret");
    expect(r.t.current().messages.at(-1)?.retracted).toEqual({ reasonCode: "policy" });
  });

  test("a question that never arrived is not asked after a Stop", async () => {
    const stop = new AbortController();
    const { api, seen } = mockApi((req) => {
      if (isAsk(req)) {
        stop.abort();
        throw new TypeError("offline");
      }
      return refused("not_found", 404);
    });
    const t = thread();
    await runChatTurn(api, TURN, t.dispatch, stop.signal);
    expect(seen.filter(isAsk)).toHaveLength(1);
    expect(t.lines()).toEqual(["user: hi (stopped)"]);
    expect(t.current().streaming).toBe(false);
  });

  test("signing out while the chat is being created sends nothing", async () => {
    const ways = [
      [LEFT_CHAT, 1],
      [SIGNED_OUT, 0],
    ] as const;
    for (const [reason, asks] of ways) {
      const leave = new AbortController();
      const { api, seen } = mockApi((req) => {
        if (isAsk(req)) return sse([DONE]);
        leave.abort(reason);
        return json(detail([]).session);
      });
      const t = thread();
      await runChatTurn(api, { ...TURN, chatId: null }, t.dispatch, leave.signal);
      expect(seen.filter(isAsk)).toHaveLength(asks);
    }
    // Leaving first and signing out a moment later sends nothing either.
    const leave = new AbortController();
    const session = new AbortController();
    const { api, seen } = mockApi(() => {
      leave.abort(LEFT_CHAT);
      session.abort(SIGNED_OUT);
      return json(detail([]).session);
    });
    const asked = { ...TURN, chatId: null };
    await runChatTurn(api, asked, () => undefined, leave.signal, undefined, session.signal);
    expect(seen.filter(isAsk)).toEqual([]);
  });

  test("an answer that can't be stopped and falls silent is read from the stored chat", async () => {
    const stored = detail([
      { role: "user", content: "hi" },
      { role: "assistant", content: "Half of it" },
    ]);
    const r = running(() => refused("not_found", 404), stored);
    r.stream.push(delta(1, "hi") + delta(2, "Half"));
    await until(() => r.t.lines().at(-1) === "assistant: Half");
    await withShortWaits(async () => {
      r.stop.abort();
      await r.turn;
    });
    expect(r.t.lines()).toEqual(["user: hi", "assistant: Half of it"]);
    expect(r.t.current()).toMatchObject({ streaming: false, stopping: false });
  });

  test("when the stored chat stays silent too, the composer is still freed", async () => {
    const r = running(() => refused("not_found", 404), "silent");
    r.stream.push(delta(1, "hi") + delta(2, "Half"));
    await until(() => r.t.lines().at(-1) === "assistant: Half");
    await withShortWaits(async () => {
      r.stop.abort();
      await r.turn;
    });
    expect(r.t.lines()).toEqual(["user: hi", "assistant: Half"]);
    expect(r.t.current()).toMatchObject({ streaming: false, stopping: false });
    expect(r.t.current().messages.at(-1)?.status).toBe("failed");
  });

  test("frames that are gone send the reader to the stored chat", async () => {
    const stored = detail([
      { role: "user", content: "hi" },
      { role: "assistant", content: "The whole answer" },
    ]);
    const r = running(() => json({}), stored);
    r.stream.push(
      `${delta(1, "hi")}${delta(2, "The")}event: failed\ndata: {"reason":"replay_lost"}\n\n`,
    );
    r.stream.end();
    await r.turn;
    expect(r.t.lines()).toEqual(["user: hi", "assistant: The whole answer"]);
    expect(r.t.current().error).toBeNull();
  });

  test("before any text, the question itself says it was stopped", async () => {
    const r = running(() => json({ id: RUN, status: "cancelled" }));
    await until(() => r.seen.some(isAsk));
    r.stop.abort();
    r.stream.push(delta(1, "hi") + CANCELLED);
    r.stream.end();
    await r.turn;
    expect(r.t.lines()).toEqual(["user: hi (stopped)"]);
    const html = renderToStaticMarkup(<ChatThreadView thread={r.t.current()} />);
    expect(html).toContain("Stopped");
  });

  test("too late: the finished answer is shown whole", async () => {
    const r = running(() => json({ id: RUN, status: "completed" }));
    r.stream.push(delta(1, "hi") + delta(2, "Half"));
    await until(() => r.t.lines().at(-1) === "assistant: Half");
    r.stop.abort();
    r.stream.push(delta(3, " an answer, and the rest.") + DONE);
    r.stream.end();
    await r.turn;
    expect(r.t.lines()).toEqual(["user: hi", "assistant: Half an answer, and the rest."]);
  });

  test("says so when the server refuses it", async () => {
    const r = running(() => refused("not_found", 404));
    r.stream.push(delta(1, "hi") + delta(2, "Half"));
    await until(() => r.t.lines().at(-1) === "assistant: Half");
    r.stop.abort();
    await until(() => r.t.current().error === STOP_FAILED);
    r.stream.push(delta(3, " and more") + DONE);
    r.stream.end();
    await r.turn;
    expect(r.t.lines().at(-1)).toBe("assistant: Half and more");
  });

  test("leaving the chat is not a Stop", async () => {
    const r = running(() => json({ id: RUN, status: "cancelled" }));
    r.stream.push(delta(1, "hi") + delta(2, "Half"));
    await until(() => r.t.lines().at(-1) === "assistant: Half");
    r.stop.abort(LEFT_CHAT);
    await r.turn;
    await new Promise((done) => setTimeout(done, 10));
    expect(r.seen.filter(isCancel)).toEqual([]);
    expect(r.t.actions).not.toContain("stopping");
  });
});

describe("opening a chat that is still being answered", () => {
  const STORED = detail([
    { role: "user", content: "hi" },
    { role: "assistant", content: "An answer" },
  ]);

  test("shows the question and the answer so far, then the stored messages", async () => {
    const stream = handFed();
    const { api, seen } = mockApi((req) => (isStream(req) ? stream.response() : json(STORED)));
    const t = thread();
    t.dispatch({ type: "load", thread: threadFromDetail(detail([], RUN)) });
    const run = { chatId: CHAT, runId: RUN };
    const joined = rejoinChatRun(api, run, t.dispatch, new AbortController().signal);
    expect(t.current().streaming).toBe(true);
    // Until the first frame there is no question to show, and no empty bubble either.
    expect(renderToStaticMarkup(<ChatThreadView thread={t.current()} />)).not.toContain(
      "msg__stack",
    );
    stream.push(delta(1, "hi") + delta(2, "An "));
    await until(() => t.lines().at(-1) === "assistant: An ");
    expect(t.lines()).toEqual(["user: hi", "assistant: An "]);
    stream.push(delta(3, "answer") + DONE);
    stream.end();
    await joined;
    expect(seen.map((s) => s.method)).toEqual(["GET", "GET"]);
    expect(t.current().messages.map((m) => m.id)).toEqual(["m1", "m2"]);
    expect(t.current().streaming).toBe(false);
  });

  test("a run that ended meanwhile is read from the chat; a dead server says what to do", async () => {
    const over = mockApi((req) => (isStream(req) ? refused("not_found", 404) : json(STORED)));
    const t = thread();
    const run = { chatId: CHAT, runId: RUN };
    await rejoinChatRun(over.api, run, t.dispatch, new AbortController().signal);
    expect(t.lines()).toEqual(["user: hi", "assistant: An answer"]);

    const down = mockApi((req) =>
      isStream(req) ? refused("not_found", 404) : refused("internal", 500),
    );
    const u = thread();
    await rejoinChatRun(down.api, run, u.dispatch, new AbortController().signal);
    expect(u.current().error).toBe(STREAM_LOST);
    expect(u.current().streaming).toBe(false);
  });

  test("a finished answer stays finished when the stored chat doesn't arrive", async () => {
    const stream = handFed();
    const { api } = mockApi((req) =>
      isStream(req) ? stream.response() : new Promise<Response>(() => undefined),
    );
    const t = thread();
    const run = { chatId: CHAT, runId: RUN };
    stream.push(delta(1, "hi") + delta(2, "An answer") + DONE);
    stream.end();
    await withShortWaits(() => rejoinChatRun(api, run, t.dispatch, new AbortController().signal));
    expect(t.lines()).toEqual(["user: hi", "assistant: An answer"]);
    expect(t.current()).toMatchObject({ streaming: false, error: null });
    expect(t.current().messages.at(-1)?.status).toBe("done");
  });

  test("a chat read again never replaces a newer turn", () => {
    const t = thread();
    const old = { userId: "u1", assistantId: "a1" };
    t.dispatch({ type: "user-sent", turn: old, text: "old" });
    t.dispatch({ type: "stopped", turn: old });
    t.dispatch({ type: "user-sent", turn: { userId: "u2", assistantId: "a2" }, text: "new" });
    t.dispatch({ type: "reloaded", turn: old, thread: threadFromDetail(STORED) });
    expect(t.lines()).toEqual(["user: old (stopped)", "user: new", "assistant: "]);
  });

  test("a late report about an older turn does not end the newer one", () => {
    const old = { userId: "u1", assistantId: "a1" };
    const half = { type: "delta", id: null } as const;
    const late: ThreadAction[] = [
      { type: "lost", turn: old },
      { type: "turn-failed", turn: old, message: "No." },
      { type: "stream-event", turn: old, event: { type: "failed", id: null, reason: "x" } },
      { type: "stream-event", turn: old, event: { type: "done", ...NO_IDS } },
    ];
    for (const action of late) {
      const t = thread();
      t.dispatch({ type: "user-sent", turn: old, text: "old" });
      t.dispatch({ type: "stream-event", turn: old, event: { ...half, text: "old" } });
      t.dispatch({ type: "stream-event", turn: old, event: { ...half, text: "Half" } });
      t.dispatch({ type: "stopped", turn: old });
      t.dispatch({ type: "user-sent", turn: { userId: "u2", assistantId: "a2" }, text: "new" });
      t.dispatch(action);
      expect(t.current()).toMatchObject({ streaming: true, error: null });
    }
  });

  test("a stopped turn still says so after a reload", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView
        thread={threadFromDetail(
          detail([
            { role: "user", content: "hi" },
            { role: "assistant", content: "Half", isStopped: true },
          ]),
        )}
      />,
    );
    expect(html).toContain("Stopped");
  });

  test("a cut-off or failed answer says so, live and after a reload", async () => {
    const { api, seen } = mockApi(() =>
      sse([`${delta(1, "hi")}${delta(2, "Half")}event: truncated\ndata: {}\n\n`]),
    );
    const t = thread();
    await runChatTurn(api, TURN, t.dispatch);
    // The frame ends the run, so nothing goes looking for the rest of it.
    expect(seen.filter(isStream)).toEqual([]);
    expect(t.current()).toMatchObject({ streaming: false, error: null });
    const show = (it: ChatThread) => renderToStaticMarkup(<ChatThreadView thread={it} />);
    expect(show(t.current())).toContain("Cut off");
    const stored = (finishOutcome: string) =>
      threadFromDetail(
        detail([
          { role: "user", content: "hi" },
          { role: "assistant", content: "Half", finishOutcome },
        ]),
      );
    expect(show(stored("truncated"))).toContain("Cut off");
    expect(show(stored("failed"))).toContain("Unfinished");
    expect(show(stored("completed"))).not.toContain("msg__ending");
  });

  test("a dropped connection shows that it is being restored", () => {
    const t = thread();
    const turn = { userId: "u1", assistantId: "a1" };
    t.dispatch({ type: "user-sent", turn, text: "hi" });
    t.dispatch({ type: "link", turn, up: false });
    expect(renderToStaticMarkup(<ChatThreadView thread={t.current()} />)).toContain("Reconnecting");
    t.dispatch({ type: "link", turn, up: true });
    expect(renderToStaticMarkup(<ChatThreadView thread={t.current()} />)).not.toContain(
      "Reconnecting",
    );
  });
});
