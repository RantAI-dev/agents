import { describe, expect, test } from "bun:test";
import { ApiRequestError } from "@rantai/api-client";
import { OriginSessionStore } from "../session/tokenStore";
import { MobileApi, StaleSessionError } from "./mobileApi";
import { REFRESH_PATH, RefreshUnavailableError, createRefreshTransport } from "./refreshTransport";
import { FakeRantaiServer, MemorySecureStore, deferred, until } from "./testing/fakeServer";

const ORIGIN = "https://cloud.rantai.id";

function setup(tag = "a1") {
  const server = new FakeRantaiServer(ORIGIN);
  const secureStore = new MemorySecureStore();
  const signedOut: string[] = [];
  const store = new OriginSessionStore({
    origin: ORIGIN,
    secureStore,
    refresh: createRefreshTransport(server.fetch),
    onSignedOut: (o) => signedOut.push(o),
  });
  const authRequired: string[] = [];
  const api = new MobileApi({
    store,
    fetch: server.fetch,
    onAuthRequired: (o) => authRequired.push(o),
  });
  const pair = server.issue(tag);
  return { server, secureStore, store, api, pair, authRequired, signedOut };
}

function assertNoTokenInUrl(url: URL): void {
  expect(url.search).not.toMatch(/rs[ar]_/);
  expect(url.hash).toBe("");
  expect(url.href).not.toMatch(/token|rs[ar]_/i);
}

describe("MobileApi bearer transport", () => {
  test("every call sends Authorization: Bearer rsa_, credentials omit, no cookie, no URL token", async () => {
    const { server, store, api, pair } = setup();
    await store.setSession(pair);

    const caps = await api.fetchCapabilities();
    const projects = await api.listProjects();
    const created = await api.createChat({ title: "Quarterly plan", isIncognito: false });
    const chats = await api.listChats();

    expect(caps.permissions).toEqual(["chat.use"]);
    expect(projects.data[0]?.name).toBe("Ops");
    expect(created.title).toBe("Quarterly plan");
    expect(chats.data.map((c) => c.id)).toEqual([created.id]);
    expect(server.seen).toHaveLength(4);
    for (const req of server.seen) {
      expect(req.authorization).toBe(`Bearer ${pair.accessToken}`);
      expect(req.credentials).toBe("omit");
      expect(req.cookie).toBeNull();
      assertNoTokenInUrl(req.url);
    }
    const post = server.requestsTo("/v1/chats").find((r) => r.method === "POST");
    expect(JSON.parse(post?.body ?? "")).toEqual({ title: "Quarterly plan", isIncognito: false });
    expect(api.authState).toBe("signed_in");
  });

  test("createChat sends only the fields given, matching CreateChatRequest", async () => {
    const { server, store, api, pair } = setup();
    await store.setSession(pair);
    const chat = await api.createChat({ isIncognito: true });
    expect(chat.isIncognito).toBe(true);
    expect(JSON.parse(server.seen[0]?.body ?? "")).toEqual({ isIncognito: true });
    expect((await api.listChats()).data).toEqual([]);
  });

  test("streams carry the bearer header and Last-Event-ID, never a query-string cursor", async () => {
    const { server, store, api, pair } = setup();
    await store.setSession(pair);
    const resumed = api.resumeRunStream("c1", server.runId, `${server.runId}:4`, () => undefined);
    await until(() => server.streams.length === 1, "stream");
    server.streams[0]?.frame(null, "done");
    server.streams[0]?.end();
    expect((await resumed).outcome).toBe("done");
    const req = server.streams[0]?.request;
    expect(req?.url.pathname).toBe(`/v1/chats/c1/runs/${server.runId}/stream`);
    expect(req?.lastEventId).toBe(`${server.runId}:4`);
    expect(req?.authorization).toBe(`Bearer ${pair.accessToken}`);
    expect(req?.credentials).toBe("omit");
    expect(req?.url.search).toBe("");
  });
});

describe("401 single-flight refresh", () => {
  test("three simultaneous 401s trigger exactly one POST /v1/auth/refresh, then all retry", async () => {
    const { server, secureStore, store, api } = setup();
    // RAM holds an access token the server already expired; the stored refresh token is live.
    await store.setSession({ accessToken: "rsa_stale", refreshToken: "rsr_a1" });
    server.validAccess.clear();
    const gate = deferred();
    server.refreshGate = gate.promise;

    const calls = Promise.all([api.listChats(), api.listProjects(), api.fetchCapabilities()]);
    await until(() => server.seen.filter((r) => r.status === 401).length === 3, "three 401s");
    gate.resolve();
    const [chats, projects, caps] = await calls;

    expect(chats.data).toEqual([]);
    expect(projects.data).toHaveLength(1);
    expect(caps.userId).toBeDefined();
    expect(server.refreshCalls).toBe(1);
    const refresh = server.requestsTo(REFRESH_PATH);
    expect(refresh).toHaveLength(1);
    expect(refresh[0]?.authorization).toBeNull();
    expect(refresh[0]?.credentials).toBe("omit");
    expect(JSON.parse(refresh[0]?.body ?? "")).toEqual({ refreshToken: "rsr_a1" });
    assertNoTokenInUrl(refresh[0]?.url ?? new URL(ORIGIN));

    const retries = server.seen.filter((r) => r.status === 200 && r.url.pathname !== REFRESH_PATH);
    expect(retries).toHaveLength(3);
    for (const r of retries) expect(r.authorization).toBe("Bearer rsa_rot_1");
    expect(store.peekAccessToken()).toBe("rsa_rot_1");
    expect(secureStore.values()).toEqual(["rsr_rot_1"]);
    expect(secureStore.values().some((v) => v.startsWith("rsa_"))).toBe(false);
  });

  test("a revoked refresh clears the session and surfaces auth_required once", async () => {
    const { server, secureStore, store, api, authRequired, signedOut } = setup();
    await store.setSession({ accessToken: "rsa_stale", refreshToken: "rsr_reused" });
    server.validAccess.clear();

    const results = await Promise.allSettled([api.listChats(), api.listProjects()]);

    for (const r of results) {
      expect(r.status).toBe("rejected");
      if (r.status === "rejected") {
        expect(r.reason).toBeInstanceOf(ApiRequestError);
        expect((r.reason as ApiRequestError).status).toBe(401);
      }
    }
    expect(server.refreshCalls).toBe(1);
    expect(api.authState).toBe("auth_required");
    expect(authRequired).toEqual([ORIGIN]);
    expect(signedOut).toEqual([ORIGIN]);
    expect(secureStore.items.size).toBe(0);
    expect(store.peekAccessToken()).toBeNull();
  });

  test("a transient refresh failure keeps the stored family for the next attempt", async () => {
    const { store, secureStore } = setup();
    const flaky = new OriginSessionStore({
      origin: ORIGIN,
      secureStore,
      refresh: createRefreshTransport(async () => new Response("", { status: 503 })),
    });
    await flaky.setSession({ accessToken: "rsa_x", refreshToken: "rsr_keep" });
    await expect(flaky.refreshOnce()).rejects.toBeInstanceOf(RefreshUnavailableError);
    expect(await flaky.hasStoredSession()).toBe(true);
    expect(store.peekAccessToken()).toBeNull();
  });

  test("the rotated expiresAt from TokenPair becomes the RAM token deadline", async () => {
    const outcome = await createRefreshTransport(
      async () =>
        new Response(
          JSON.stringify({
            sessionId: "s",
            accessToken: "rsa_n",
            refreshToken: "rsr_n",
            expiresAt: "2026-11-28T09:00:00.000Z",
          }),
          { status: 200 },
        ),
    )(ORIGIN as never, "rsr_old");
    expect(outcome).toEqual({
      kind: "rotated",
      pair: {
        accessToken: "rsa_n",
        refreshToken: "rsr_n",
        accessExpiresAtMs: Date.parse("2026-11-28T09:00:00.000Z"),
      },
    });
  });
});

describe("MobileApi.close fences late results", () => {
  test("a response that lands after close rejects with StaleSessionError", async () => {
    const { server, store, api, pair } = setup();
    await store.setSession(pair);
    const gate = deferred();
    server.responseGate = gate.promise;
    const pending = api.listChats();
    await until(() => server.seen.length === 1, "request");
    api.close();
    gate.resolve();
    await expect(pending).rejects.toBeInstanceOf(StaleSessionError);
    await expect(api.listProjects()).rejects.toBeInstanceOf(StaleSessionError);
    expect(store.peekAccessToken()).toBeNull();
  });

  test("close aborts open streams and drops their later frames", async () => {
    const { server, store, api, pair } = setup();
    await store.setSession(pair);
    const events: string[] = [];
    const run = api.sendMessageStream("c1", "hi", "r1", (e) => events.push(e.type));
    await until(() => server.streams.length === 1, "stream");
    server.streams[0]?.frame(`${server.runId}:0`, "start");
    await until(() => events.length === 1, "start event");
    expect(api.activeStreams).toBe(1);
    api.close();
    server.streams[0]?.frame(`${server.runId}:1`, "delta", { text: "leak" });
    await expect(run).rejects.toBeInstanceOf(StaleSessionError);
    expect(server.streams[0]?.request.signal.aborted).toBe(true);
    expect(events).toEqual(["start"]);
    expect(api.activeStreams).toBe(0);
  });
});
