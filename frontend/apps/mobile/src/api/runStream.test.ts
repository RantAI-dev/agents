import { describe, expect, test } from "bun:test";
import type { ChatStreamEvent } from "@rantai/api-client";
import { OriginSessionStore } from "../session/tokenStore";
import { MobileApi } from "./mobileApi";
import { createRefreshTransport } from "./refreshTransport";
import { ChatRunSession, MemoryCursorStore, parseEventId } from "./runStream";
import { FakeRantaiServer, MemorySecureStore, until } from "./testing/fakeServer";

const ORIGIN = "https://cloud.rantai.id";
const CHAT = "0193a000-0000-7000-8000-0000000000c1";

class ManualTimers {
  readonly pending: Array<{ callback: () => void; delayMs: number }> = [];
  readonly set = (callback: () => void, delayMs: number) => {
    const entry = { callback, delayMs };
    this.pending.push(entry);
    return () => {
      const i = this.pending.indexOf(entry);
      if (i !== -1) this.pending.splice(i, 1);
    };
  };
  fire(): void {
    const next = this.pending.shift();
    next?.callback();
  }
}

async function setup(options: { cursors?: MemoryCursorStore; graceWindowMs?: number } = {}) {
  const server = new FakeRantaiServer(ORIGIN);
  const store = new OriginSessionStore({
    origin: ORIGIN,
    secureStore: new MemorySecureStore(),
    refresh: createRefreshTransport(server.fetch),
  });
  await store.setSession(server.issue("a1"));
  const api = new MobileApi({ store, fetch: server.fetch });
  const events: ChatStreamEvent[] = [];
  const refetched: string[] = [];
  const timers = new ManualTimers();
  let clock = 1_000;
  const cursors = options.cursors ?? new MemoryCursorStore();
  const run = new ChatRunSession({
    api,
    chatId: CHAT,
    onEvent: (e) => events.push(e),
    onRefetch: (_chat, reason) => refetched.push(reason),
    cursors,
    setTimer: timers.set,
    now: () => clock,
    ...(options.graceWindowMs !== undefined ? { graceWindowMs: options.graceWindowMs } : {}),
  });
  const advance = (ms: number) => {
    clock += ms;
  };
  const id = (seq: number) => `${server.runId}:${seq}`;
  return { server, api, run, events, refetched, timers, cursors, advance, id };
}

describe("parseEventId", () => {
  test("splits the canonical {run_id}:{seq} id", () => {
    expect(parseEventId("0193a000-0000-7000-8000-0000000000aa:12")).toEqual({
      runId: "0193a000-0000-7000-8000-0000000000aa",
      seq: 12,
    });
  });
  test.each([null, "", "nocolon", ":3", "run:-1", "run:1.5", "run:x"])("rejects %p", (raw) => {
    expect(parseEventId(raw)).toBeNull();
  });
});

describe("ChatRunSession background suspension", () => {
  test("resumes with Last-Event-ID and merges missed deltas without duplicating frames", async () => {
    const { server, run, events, cursors, id } = await setup();
    const sent = run.send("Say hello world");
    await until(() => server.streams.length === 1, "POST stream");
    const post = server.streams[0];
    expect(post?.request.method).toBe("POST");
    expect(post?.request.url.pathname).toBe(`/v1/chats/${CHAT}/messages`);
    expect(JSON.parse(post?.request.body ?? "")).toEqual({
      content: "Say hello world",
      runId: run.currentRunId,
    });

    post?.frame(id(0), "start");
    post?.frame(id(1), "delta", { text: "Hel" });
    post?.frame(id(2), "delta", { text: "lo" });
    await until(() => events.length === 3, "first frames");
    await run.controller.settled();
    expect(await cursors.get(server.runId)).toBe(id(2));

    run.appState("background");
    expect(run.state.phase.kind).toBe("suspended");
    expect(post?.request.signal.aborted).toBe(true);
    await sent;
    // Anything the dead socket still delivers is ignored.
    post?.frame(id(3), "delta", { text: "LEAK" });

    run.appState("active");
    await until(() => server.streams.length === 2, "resume stream");
    const resume = server.streams[1];
    expect(resume?.request.method).toBe("GET");
    expect(resume?.request.url.pathname).toBe(`/v1/chats/${CHAT}/runs/${server.runId}/stream`);
    expect(resume?.request.url.search).toBe("");
    expect(resume?.request.lastEventId).toBe(id(2));
    expect(resume?.request.authorization).toBe("Bearer rsa_a1");
    expect(resume?.request.credentials).toBe("omit");

    // The replay overlaps the cursor by one frame; it must not be rendered twice.
    resume?.frame(id(2), "delta", { text: "lo" });
    resume?.frame(id(3), "delta", { text: " world" });
    resume?.frame(null, "done");
    resume?.end();
    await run.idle();
    await run.controller.settled();

    expect(run.transcript).toBe("Hello world");
    expect(events.map((e) => e.id)).toEqual([id(0), id(1), id(2), id(3), null]);
    expect(run.state.phase.kind).toBe("finished");
    expect(await cursors.get(server.runId)).toBeNull();
    expect(server.streams).toHaveLength(2);
  });

  test("guardrail frames mask a span of the answer, or withdraw it, after the user echo", async () => {
    const { server, run, events, id } = await setup();
    void run.send("Who is Budi?");
    await until(() => server.streams.length === 1, "POST stream");
    const post = server.streams[0];
    post?.frame(id(0), "start");
    post?.frame(id(1), "delta", { text: "Who is Budi?" });
    post?.frame(id(2), "delta", { text: "NIK 3171234567890001 ok" });
    post?.frame(id(3), "redact", { kind: "redact", start: 4, end: 20, label: "NIK", slot: 0 });
    await until(() => events.length === 4, "redact frame");
    expect(run.transcript).toBe("Who is Budi?NIK [NIK] ok");

    post?.frame(id(4), "retract", { kind: "retract", reason_code: "policy", slot: 0 });
    post?.frame(id(5), "delta", { text: "late" });
    await until(() => events.length === 6, "retract frame");
    expect(run.transcript).toBe("Who is Budi?");
  });

  test("returning after the grace window refetches persisted messages instead", async () => {
    const { server, run, refetched, advance, id } = await setup({ graceWindowMs: 60_000 });
    void run.send("x");
    await until(() => server.streams.length === 1, "stream");
    server.streams[0]?.frame(id(0), "start");
    await until(() => run.currentRunId !== null, "run id");
    run.appState("background");
    advance(60_001);
    run.appState("active");
    await run.controller.settled();
    expect(server.streams).toHaveLength(1);
    expect(server.requestsTo(`/v1/chats/${CHAT}`)).toHaveLength(1);
    expect(refetched).toEqual(["grace_expired"]);
    expect(run.state.phase.kind).toBe("finished");
  });

  test("a dropped connection reconnects on the backoff timer from the last cursor", async () => {
    const { server, run, events, timers, id } = await setup();
    void run.send("hi");
    await until(() => server.streams.length === 1, "POST stream");
    server.streams[0]?.frame(id(0), "start");
    server.streams[0]?.frame(id(1), "delta", { text: "a" });
    server.streams[0]?.end();
    await run.idle();
    expect(run.state.phase.kind).toBe("reconnecting");
    expect(timers.pending[0]?.delayMs).toBe(500);

    timers.fire();
    await until(() => server.streams.length === 2, "reconnect");
    expect(server.streams[1]?.request.lastEventId).toBe(id(1));
    server.streams[1]?.frame(id(2), "delta", { text: "b" });
    server.streams[1]?.frame(null, "done");
    server.streams[1]?.end();
    await run.idle();
    expect(run.transcript).toBe("ab");
    expect(events.filter((e) => e.type === "delta")).toHaveLength(2);
    expect(run.state.phase.kind).toBe("finished");
  });

  test("cold start resumes from the persisted cursor and skips frames at or before it", async () => {
    const cursors = new MemoryCursorStore();
    const { server, run, events, id } = await setup({ cursors });
    await cursors.set(server.runId, id(3));
    await run.resume(server.runId);
    await until(() => server.streams.length === 1, "resume stream");
    expect(server.streams[0]?.request.lastEventId).toBe(id(3));
    server.streams[0]?.frame(id(3), "delta", { text: "old" });
    server.streams[0]?.frame(id(4), "delta", { text: "new" });
    server.streams[0]?.frame(null, "done");
    server.streams[0]?.end();
    await run.idle();
    expect(run.transcript).toBe("new");
    expect(events.map((e) => e.id)).toEqual([id(4), null]);
  });

  test("a repeated question that had arrived is followed, not asked again", async () => {
    const { server, run, id } = await setup();
    server.askedRunIds.add(server.runId);
    await Promise.race([run.send("hi", server.runId), until(() => server.streams.length === 1)]);
    expect(run.error).toBeNull();
    expect(server.streams[0]?.request.url.pathname).toBe(
      `/v1/chats/${CHAT}/runs/${server.runId}/stream`,
    );
    server.streams[0]?.frame(id(1), "delta", { text: "hi" });
    server.streams[0]?.frame(id(2), "delta", { text: "Yes" });
    server.streams[0]?.frame(null, "done");
    server.streams[0]?.end();
    await run.idle();
    expect([run.question, run.answer]).toEqual(["hi", "Yes"]);

    // Under a new run id a conflict is the server's refusal, and is reported.
    const other = await setup();
    other.server.askedRunIds.has = () => true;
    await other.run.send("hi");
    expect(other.run.error).toMatchObject({ status: 409 });
  });

  test("a failed run is terminal and does not reconnect", async () => {
    const { server, run, timers, id } = await setup();
    void run.send("hi");
    await until(() => server.streams.length === 1, "stream");
    server.streams[0]?.frame(id(0), "start");
    server.streams[0]?.frame(id(1), "failed", { reason: "provider_unavailable" });
    server.streams[0]?.end();
    await run.idle();
    expect(run.state.phase.kind).toBe("finished");
    expect(timers.pending).toHaveLength(0);
  });
});
