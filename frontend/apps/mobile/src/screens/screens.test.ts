import { describe, expect, test } from "bun:test";
import type { ChatSessionDto } from "@rantai/api-client";
import { AccountSession } from "../api/accountSession";
import { FakeRantaiServer, MemorySecureStore, deferred, until } from "../api/testing/fakeServer";
import { computeCodeChallenge } from "../auth/pkce";
import { normalizeServerOrigin } from "../session/origin";
import type { FetchFn } from "../session/tokenStore";
import { ChatListController, ChatThreadController } from "./chatScreens";
import { LoginScreenController } from "./loginScreen";
import {
  LOGIN_STATE,
  Navigator,
  isTabBarVisible,
  navigationReducer,
  parseDeepLink,
} from "./navigation";
import { ScreenRoutes } from "./testing/screenServer";

const CLOUD = "https://cloud.rantai.id";
const ONPREM = "https://agents.company.corp";
const REDIRECT = "https://cloud.rantai.id/auth/callback";
const CHAT = "0193a000-0000-7000-8000-0000000000c1";

function world() {
  const cloud = new ScreenRoutes(new FakeRantaiServer(CLOUD));
  const onprem = new ScreenRoutes(new FakeRantaiServer(ONPREM));
  const fetch: FetchFn = (req, init) =>
    (new URL(req.url).origin === ONPREM ? onprem : cloud).fetch(req, init);
  const secureStore = new MemorySecureStore();
  const account = new AccountSession({ secureStore, fetch });
  return { cloud, onprem, fetch, secureStore, account };
}

describe("navigation", () => {
  test("stack transitions: push, dedupe, pop, replace, tabs, reset", () => {
    let s = navigationReducer(LOGIN_STATE, { type: "push", route: { name: "settings" } });
    expect(s).toBe(LOGIN_STATE); // nothing authenticated stacks on top of login
    s = navigationReducer(s, { type: "select_tab", tab: "chats" });
    expect(isTabBarVisible(s)).toBe(true);
    const thread = { name: "chat_thread", chatId: CHAT } as const;
    s = navigationReducer(s, { type: "push", route: thread });
    expect(navigationReducer(s, { type: "push", route: thread })).toBe(s);
    expect(isTabBarVisible(s)).toBe(false);
    s = navigationReducer(s, { type: "replace", route: { name: "prism_viewer", prismId: "p1" } });
    expect(s.stack.map((r) => r.name)).toEqual(["chats", "prism_viewer"]);
    s = navigationReducer(s, { type: "pop" });
    expect(navigationReducer(s, { type: "pop" })).toBe(s);
    expect(navigationReducer(s, { type: "reset_to_login" })).toBe(LOGIN_STATE);
  });

  test("deep links route chats, Prisms, tabs and callbacks; everything else is refused", () => {
    expect(parseDeepLink(`id.rantai.agents://chat/${CHAT}`)).toEqual({
      kind: "route",
      stack: [{ name: "chats" }, { name: "chat_thread", chatId: CHAT }],
    });
    expect(parseDeepLink("https://cloud.rantai.id/prism/p-1")).toEqual({
      kind: "route",
      stack: [{ name: "chats" }, { name: "prism_viewer", prismId: "p-1" }],
    });
    expect(parseDeepLink("id.rantai.agents://projects")).toEqual({
      kind: "route",
      stack: [{ name: "projects" }],
    });
    const cb = "id.rantai.agents://callback?code=c&state=s";
    expect(parseDeepLink(cb)).toEqual({ kind: "auth_callback", url: cb });
    expect(parseDeepLink(`${REDIRECT}?code=c`)?.kind).toBe("auth_callback");
    const branded = { schemes: ["rantai"], webHosts: ["app.rantai.ai"] };
    expect(parseDeepLink("rantai://chat/abc", branded)?.kind).toBe("route");
    expect(parseDeepLink("rantai://auth/callback?code=c", branded)?.kind).toBe("auth_callback");
    expect(parseDeepLink("https://app.rantai.ai/chat/abc", branded)?.kind).toBe("route");
    for (const bad of [
      "https://evil.example/chat/abc",
      "https://cloud.rantai.id:8443/chat/abc",
      "https://user@cloud.rantai.id/chat/abc",
      "rantai://chat/abc",
      "javascript:alert(1)",
      "id.rantai.agents://chat/../../etc",
      "id.rantai.agents://settings/%2E%2E/chat/x",
      "id.rantai.agents://chat/a%20b",
      "id.rantai.agents://chat/abc/extra",
      "id.rantai.agents://chat/ab\tc",
      "id.rantai.agents://billing/topup",
      "not a url",
    ]) {
      expect(parseDeepLink(bad)).toBeNull();
    }
  });

  test("a link opened while signed out is parked and replayed after sign-in", () => {
    const nav = new Navigator();
    nav.openDeepLink(`id.rantai.agents://chat/${CHAT}`, false);
    expect(nav.route).toEqual({ name: "login" });
    nav.signedIn();
    expect(nav.state.stack).toEqual([{ name: "chats" }, { name: "chat_thread", chatId: CHAT }]);
    nav.openDeepLink("id.rantai.agents://prism/p1", false);
    nav.resetToLogin(); // sign-out drops it; the next account must not land there
    nav.signedIn();
    expect(nav.state.stack).toEqual([{ name: "chats" }]);
  });
});

describe("LoginScreenController", () => {
  test("Cloud SSO: discovery, PKCE browser leg, code exchange, bearer session", async () => {
    const { cloud, fetch, account } = world();
    let opened = "";
    const login = new LoginScreenController({
      account,
      fetch,
      cloud: { origin: CLOUD, universalLinkRedirect: REDIRECT },
      browser: {
        openAuthSession: async (authorizeUrl, redirectUri) => {
          opened = authorizeUrl;
          expect(redirectUri).toBe(REDIRECT);
          return cloud.authorize(authorizeUrl, "cloud01");
        },
      },
    });
    login.selectCloud();
    expect(await login.discover("ana@acme.id")).toBe("oidc");
    expect(await login.signIn()).toBe(true);
    const url = new URL(opened);
    expect(url.pathname).toBe("/v1/auth/mobile/authorize");
    expect(url.searchParams.get("code_challenge_method")).toBe("S256");
    const [exchange] = cloud.exchanges;
    expect(Object.keys(exchange ?? {}).sort()).toEqual(["code", "codeVerifier", "redirectUri"]);
    expect(await computeCodeChallenge(String(exchange?.codeVerifier))).toBe(
      url.searchParams.get("code_challenge") ?? "",
    );
    expect(login.state.step).toBe("signed_in");
    expect(login.state.session?.origin).toBe(normalizeServerOrigin(CLOUD));
    expect(account.api?.origin).toBe(normalizeServerOrigin(CLOUD));
    await account.api?.listChats();
    expect(cloud.server.requestsTo("/v1/chats")[0]?.authorization).toBe("Bearer rsa_cloud01");
  });

  test("switching server mid-flow burns the pending authorization", async () => {
    const { cloud, onprem, fetch, account } = world();
    const browser = deferred<string | null>();
    let authorizeUrl = "";
    const login = new LoginScreenController({
      account,
      fetch,
      cloud: { origin: CLOUD, universalLinkRedirect: REDIRECT },
      browser: {
        openAuthSession: (u) => {
          authorizeUrl = u;
          return browser.promise;
        },
      },
    });
    expect(login.selectOnPrem("http://agents.company.corp")).toBe(false);
    expect(login.state.error).toBe("invalid_origin");
    expect(login.selectOnPrem(`${ONPREM}/`)).toBe(true);
    const signing = login.signIn();
    await until(() => authorizeUrl !== "", "browser opened");
    expect(new URL(authorizeUrl).searchParams.get("redirect_uri")).toBe(
      "id.rantai.agents://callback",
    );
    const callback = onprem.authorize(authorizeUrl, "onprem1");
    login.selectCloud();
    browser.resolve(callback);
    expect(await signing).toBe(false);
    expect(await login.handleCallback(callback)).toBe(false);
    expect(login.state.error).toBe("no_pending_sign_in");
    expect(onprem.exchanges).toHaveLength(0);
    expect(account.api).toBeNull();
  });

  test("a callback carrying a token or the wrong state is rejected without exchange", async () => {
    const { cloud, fetch, account } = world();
    const callbacks = [
      (u: string) => `${cloud.authorize(u, "x")}&access_token=rsa_stolen`,
      (u: string) => cloud.authorize(u, "y").replace(/state=[^&]+/, "state=forged"),
    ];
    for (const make of callbacks) {
      const login = new LoginScreenController({
        account,
        fetch,
        cloud: { origin: CLOUD, universalLinkRedirect: REDIRECT },
        browser: { openAuthSession: async (u) => make(u) },
      });
      login.selectCloud();
      expect(await login.signIn()).toBe(false);
      expect(["token_in_redirect", "state_mismatch"]).toContain(login.state.error ?? "");
    }
    expect(cloud.exchanges).toHaveLength(0);
  });
});

function chat(id: string, isIncognito: boolean): ChatSessionDto {
  const at = "2026-11-28T08:30:00.000Z";
  return {
    id,
    title: id,
    isIncognito,
    routingMode: "fixed",
    createdAt: at,
    updatedAt: at,
    projectId: null,
  };
}

async function signedIn() {
  const w = world();
  await w.account.activate(CLOUD, w.cloud.server.issue("acct01"));
  return { ...w, source: () => w.account.api };
}

describe("ChatListController", () => {
  test("loads, hides incognito, refreshes, and starts normal/incognito/project chats", async () => {
    const { cloud, source } = await signedIn();
    cloud.injectedChats = [chat("c-visible", false), chat("c-hidden", true)];
    const list = new ChatListController(source);
    await list.load();
    expect(list.state.items.map((c) => c.id)).toEqual(["c-visible"]);
    cloud.injectedChats = [];
    const statuses: string[] = [];
    list.subscribe((s) => statuses.push(s.status));
    await list.refresh();
    expect(statuses).toEqual(["refreshing", "ready"]);
    expect(list.state.items).toEqual([]);

    const route = await list.startChat({ title: "Plan" });
    expect(route.name).toBe("chat_thread");
    await list.startChat({ incognito: true });
    await list.startChat({ projectId: "0193a000-0000-7000-8000-0000000000b1" });
    const posts = cloud.server.seen.filter(
      (r) => r.method === "POST" && r.url.pathname === "/v1/chats",
    );
    expect(posts.map((p) => JSON.parse(p.body))).toEqual([
      { title: "Plan" },
      { isIncognito: true },
      { projectId: "0193a000-0000-7000-8000-0000000000b1" },
    ]);
    expect(list.state.items.map((c) => c.isIncognito)).toEqual([false, false]);
  });
});

describe("ChatThreadController", () => {
  async function thread(now: () => number = Date.now) {
    const w = await signedIn();
    w.cloud.server.chats.push(chat(CHAT, false));
    const view = new ChatThreadController({ source: w.source, chatId: CHAT, now });
    await view.load();
    const id = (seq: number) => `${w.cloud.server.runId}:${seq}`;
    return { ...w, view, id, streams: w.cloud.server.streams };
  }

  test("send streams deltas into one assistant item and completes on done", async () => {
    const { view, id, streams } = await thread();
    expect(view.state.status).toBe("ready");
    const sent = view.send("  hello  ");
    await until(() => streams.length === 1, "POST stream");
    expect(JSON.parse(streams[0]?.request.body ?? "")).toMatchObject({ content: "hello" });
    expect(view.state.streaming).toBe("streaming");
    streams[0]?.frame(id(0), "start");
    streams[0]?.frame(id(1), "delta", { text: "hello" });
    streams[0]?.frame(id(2), "delta", { text: "Hi " });
    streams[0]?.frame(id(3), "delta", { text: "there" });
    await until(() => view.state.messages.at(-1)?.text === "Hi there", "deltas");
    await view.send("ignored while streaming");
    streams[0]?.frame(null, "done");
    streams[0]?.end();
    await sent;
    await view.idle();
    expect(view.state.messages.map((m) => [m.role, m.text, m.status])).toEqual([
      ["user", "hello", "complete"],
      ["assistant", "Hi there", "complete"],
    ]);
    expect(view.state.streaming).toBe("idle");
    expect(streams).toHaveLength(1);
  });

  test("background suspends the socket; foreground resumes with Last-Event-ID", async () => {
    const { view, id, streams } = await thread();
    const sent = view.send("count");
    await until(() => streams.length === 1, "POST stream");
    streams[0]?.frame(id(0), "start");
    streams[0]?.frame(id(1), "delta", { text: "count" });
    streams[0]?.frame(id(2), "delta", { text: "one " });
    await until(() => view.state.messages.at(-1)?.text === "one ", "first delta");
    view.appState("background");
    expect(view.state.streaming).toBe("suspended");
    expect(streams[0]?.request.signal.aborted).toBe(true);
    await sent;
    view.appState("active");
    await until(() => streams.length === 2, "resume stream");
    expect(streams[1]?.request.lastEventId).toBe(id(2));
    expect(streams[1]?.request.url.pathname).toBe(
      `/v1/chats/${CHAT}/runs/${id(0).split(":")[0]}/stream`,
    );
    streams[1]?.frame(id(2), "delta", { text: "one " }); // overlap replay
    streams[1]?.frame(id(3), "delta", { text: "two" });
    streams[1]?.frame(null, "done");
    streams[1]?.end();
    await view.idle();
    expect(view.state.messages.at(-1)).toMatchObject({ text: "one two", status: "complete" });
    expect(view.state.streaming).toBe("idle");
  });

  test("Stop ends the run, and the answer settles after the server's last corrections", async () => {
    const { view, cloud, id, streams } = await thread();
    const sent = view.send("count");
    await until(() => streams.length === 1, "POST stream");
    streams[0]?.frame(id(0), "start");
    streams[0]?.frame(id(1), "delta", { text: "count" });
    streams[0]?.frame(id(2), "delta", { text: "one 08" });
    await until(() => view.state.messages.at(-1)?.text === "one 08", "first delta");
    view.stop();
    view.stop();
    expect(view.state).toMatchObject({ stopping: true, streaming: "streaming" });
    streams[0]?.frame(id(3), "delta", { text: "12" });
    streams[0]?.frame(id(4), "redact", { start: 4, end: 8, label: "PHONE", slot: 0 });
    streams[0]?.frame(null, "cancelled");
    streams[0]?.end();
    await sent;
    await view.idle();
    const path = `/v1/chats/${CHAT}/runs/${id(0).split(":")[0]}/cancel`;
    expect(cloud.server.requestsTo(path).map((r) => r.method)).toEqual(["POST"]);
    expect(view.state).toMatchObject({ stopping: false, streaming: "idle" });
    expect(view.state.messages.at(-1)).toMatchObject({ text: "one [PHONE]", status: "complete" });
  });

  test("Stop works before the first frame, while the agent is still being chosen", async () => {
    const { view, cloud, streams } = await thread();
    void view.send("count");
    await until(() => streams.length === 1, "POST stream");
    view.stop();
    const { runId } = JSON.parse(streams[0]?.request.body ?? "");
    const path = `/v1/chats/${CHAT}/runs/${runId}/cancel`;
    await until(() => cloud.server.requestsTo(path).length === 1, "cancel");
    view.dispose();
  });

  test("opening a chat that is still being answered shows the question and the answer", async () => {
    const { view, cloud, id, streams } = await thread();
    cloud.server.activeRunId = cloud.server.runId;
    await view.load();
    await until(() => streams.length === 1, "joined stream");
    expect(streams[0]?.request.method).toBe("GET");
    expect(streams[0]?.request.lastEventId).toBeNull();
    expect(view.state.streaming).toBe("streaming");
    streams[0]?.frame(id(1), "delta", { text: "count" });
    streams[0]?.frame(id(2), "delta", { text: "one" });
    streams[0]?.frame(null, "done");
    streams[0]?.end();
    // The view hears of the end by itself, and the next question can be sent.
    await until(() => view.state.streaming === "idle", "the end");
    expect(view.state.messages.map((m) => [m.role, m.text, m.status])).toEqual([
      ["user", "count", "complete"],
      ["assistant", "one", "complete"],
    ]);
  });

  test("a run that ended while its chat was being opened is not shown twice", async () => {
    const { view, cloud, id, streams } = await thread();
    cloud.server.activeRunId = cloud.server.runId;
    cloud.server.storedMessages = [
      { id: "m1", seq: 1, role: "user", content: "count" },
      { id: "m2", seq: 2, role: "assistant", content: "one" },
    ];
    await view.load();
    await until(() => streams.length === 1, "joined stream");
    streams[0]?.frame(id(1), "delta", { text: "count" });
    streams[0]?.frame(id(2), "delta", { text: "one" });
    streams[0]?.frame(null, "done", { user_message_id: "m1", assistant_message_id: "m2" });
    streams[0]?.end();
    await until(() => view.state.streaming === "idle", "the end");
    expect(view.state.messages.map((m) => m.key)).toEqual(["m1", "m2"]);
  });

  test("reloading during the second answer shows the first turn once", async () => {
    const { view, cloud, id, streams } = await thread();
    void view.send("count");
    await until(() => streams.length === 1, "first stream");
    streams[0]?.frame(id(1), "delta", { text: "count" });
    streams[0]?.frame(id(2), "delta", { text: "one" });
    streams[0]?.frame(null, "done");
    streams[0]?.end();
    await until(() => view.state.streaming === "idle", "the first end");
    void view.send("more");
    await until(() => streams.length === 2, "second stream");
    cloud.server.storedMessages = [
      { id: "m1", seq: 1, role: "user", content: "count" },
      { id: "m2", seq: 2, role: "assistant", content: "one" },
    ];
    await view.load();
    expect(view.state.messages.map((m) => m.text)).toEqual(["count", "one", "more", ""]);
    view.dispose();
  });

  test("coming back after a long pause to a finished answer frees the composer", async () => {
    let clock = 0;
    const { view, cloud, id, streams } = await thread(() => clock);
    void view.send("count");
    await until(() => streams.length === 1, "POST stream");
    streams[0]?.frame(id(1), "delta", { text: "count" });
    await until(() => view.state.messages.at(0)?.text === "count", "echo");
    view.appState("background");
    cloud.server.storedMessages = [{ id: "m1", seq: 1, role: "user", content: "count" }];
    clock = 120_000;
    view.appState("active");
    await until(() => view.state.streaming === "idle", "refetch");
    expect(view.state.messages.map((m) => m.key)).toEqual(["m1"]);
  });

  test("frames that are gone send the reader to the stored chat", async () => {
    const { view, cloud, id, streams } = await thread();
    void view.send("count");
    await until(() => streams.length === 1, "POST stream");
    streams[0]?.frame(id(1), "delta", { text: "count" });
    streams[0]?.frame(null, "failed", { reason: "replay_lost" });
    await until(() => view.state.streaming === "idle", "refetch");
    expect(cloud.server.requestsTo(`/v1/chats/${CHAT}`)).toHaveLength(2);
    expect(view.state).toMatchObject({ messages: [], error: null });
  });

  test("a send that fails before any frame offers retry without duplicate rows", async () => {
    const { view, cloud, id, streams } = await thread();
    cloud.failMessages = 1;
    await view.send("lost");
    expect(view.state.streaming).toBe("failed");
    expect(view.state.retryContent).toBe("lost");
    expect(view.state.messages).toEqual([]);
    const retried = view.retry();
    await until(() => streams.length === 1, "retry stream");
    streams[0]?.frame(id(0), "delta", { text: "lost" });
    streams[0]?.frame(id(1), "delta", { text: "ok" });
    streams[0]?.frame(null, "done");
    streams[0]?.end();
    await retried;
    await view.idle();
    expect(view.state.messages.map((m) => m.text)).toEqual(["lost", "ok"]);
    expect(view.state.retryContent).toBeNull();
    // The same run id, so a first attempt that did arrive is not asked again.
    const asked = cloud.server.requestsTo(`/v1/chats/${CHAT}/messages`);
    expect(asked.map((r) => JSON.parse(r.body).runId)).toEqual(cloud.failedRunIds);
  });
});
