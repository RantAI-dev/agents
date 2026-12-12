import { describe, expect, test } from "bun:test";
import type { ChatStreamEvent } from "@rantai/api-client";
import { type DevicePushToken, type PushDeviceApi, PushRegistry } from "../push/pushRegistry";
import type { ServerOrigin } from "../session/origin";
import { AccountSession, NoActiveAccountError } from "./accountSession";
import { StaleSessionError } from "./mobileApi";
import { ChatRunSession } from "./runStream";
import {
  FakeRantaiServer,
  MemorySecureStore,
  SESSION_ID,
  deferred,
  multiOriginFetch,
  until,
} from "./testing/fakeServer";

const A = "https://cloud.rantai.id";
const B = "https://agents.company.corp";
const DEVICE: DevicePushToken = { provider: "apns", token: "device-token" };

class RecordingPushApi implements PushDeviceApi {
  readonly log: string[] = [];
  private next = 0;
  async register(input: { origin: ServerOrigin; sessionId: string }) {
    this.next += 1;
    this.log.push(`register ${input.origin} ${input.sessionId}`);
    return { deviceId: `dev-${this.next}` };
  }
  async deactivate(input: { origin: ServerOrigin; deviceId: string }) {
    this.log.push(`deactivate ${input.origin} ${input.deviceId}`);
  }
}

function setup() {
  const serverA = new FakeRantaiServer(A);
  const serverB = new FakeRantaiServer(B);
  const secureStore = new MemorySecureStore();
  const pushApi = new RecordingPushApi();
  const push = new PushRegistry({ getDevicePushToken: async () => DEVICE }, pushApi);
  const authRequired: string[] = [];
  const account = new AccountSession({
    secureStore,
    fetch: multiOriginFetch(serverA, serverB),
    push,
    onAuthRequired: (o) => authRequired.push(o),
  });
  return { serverA, serverB, secureStore, pushApi, push, account, authRequired };
}

describe("AccountSession origin switch", () => {
  test("switching origin aborts the in-flight stream and blocks cross-origin bleed", async () => {
    const { serverA, serverB, secureStore, pushApi, push, account } = setup();
    const apiA = await account.activate(A, serverA.issue("acct_a"));
    await account.registerPush(SESSION_ID, false);
    const eventsA: ChatStreamEvent[] = [];
    const runA = new ChatRunSession({
      api: apiA,
      chatId: "chat-a",
      onEvent: (e) => eventsA.push(e),
    });
    const sentA = runA.send("secret plan");
    await until(() => serverA.streams.length === 1, "A stream");
    serverA.streams[0]?.frame(`${serverA.runId}:0`, "start");
    serverA.streams[0]?.frame(`${serverA.runId}:1`, "delta", { text: "A only" });
    await until(() => eventsA.length === 2, "A frames");

    // A slow non-stream response from A is still outstanding when the user switches.
    const gate = deferred();
    serverA.responseGate = gate.promise;
    const lateChatsA = apiA.listChats();
    await until(() => serverA.requestsTo("/v1/chats").length === 1, "A list");

    const apiB = await account.activate(B, serverB.issue("acct_b"));

    expect(serverA.streams[0]?.request.signal.aborted).toBe(true);
    expect(apiA.isClosed).toBe(true);
    expect(apiA.activeStreams).toBe(0);
    await sentA;
    serverA.streams[0]?.frame(`${serverA.runId}:2`, "delta", { text: "bleed" });
    gate.resolve();
    await expect(lateChatsA).rejects.toBeInstanceOf(StaleSessionError);
    await expect(apiA.listProjects()).rejects.toBeInstanceOf(StaleSessionError);
    expect(eventsA.map((e) => e.id)).toEqual([`${serverA.runId}:0`, `${serverA.runId}:1`]);
    expect(runA.transcript).toBe("A only");

    // Push was torn down for A before B became usable.
    expect(pushApi.log).toEqual([`register ${A} ${SESSION_ID}`, `deactivate ${A} dev-1`]);
    expect(push.registration).toBeNull();

    // A's RAM token is gone; its refresh token stays origin-keyed for a later switch back.
    expect(account.registry.forOrigin(A).peekAccessToken()).toBeNull();
    expect(await account.registry.forOrigin(A).hasStoredSession()).toBe(true);

    const seenA = serverA.seen.length;
    const caps = await apiB.fetchCapabilities();
    expect(caps.permissions).toEqual(["chat.use"]);
    expect(serverA.seen).toHaveLength(seenA);
    for (const req of serverB.seen) {
      expect(req.authorization).toBe("Bearer rsa_acct_b");
      expect(req.credentials).toBe("omit");
    }
    expect(serverB.seen.some((r) => r.authorization?.includes("acct_a"))).toBe(false);
    expect(account.api).toBe(apiB);
    expect(secureStore.values().sort()).toEqual(["rsr_acct_a", "rsr_acct_b"]);
  });

  test("switching back to A resumes through a refresh, never reusing B's token", async () => {
    const { serverA, serverB, account } = setup();
    await account.activate(A, serverA.issue("acct_a"));
    await account.activate(B, serverB.issue("acct_b"));
    const apiA = await account.activate(A);
    await apiA.listChats();
    expect(serverA.refreshCalls).toBe(1);
    const last = serverA.seen.at(-1);
    expect(last?.authorization).toBe("Bearer rsa_rot_1");
    expect(serverA.seen.some((r) => r.authorization?.includes("acct_b"))).toBe(false);
  });

  test("sign-out aborts streams, wipes only that origin, and clears push", async () => {
    const { serverA, serverB, secureStore, pushApi, account } = setup();
    await account.activate(B, serverB.issue("acct_b"));
    const apiA = await account.activate(A, serverA.issue("acct_a"));
    await account.registerPush(SESSION_ID, false);
    const streaming = apiA.sendMessageStream("c", "hi", "r1", () => undefined);
    await until(() => serverA.streams.length === 1, "stream");

    await account.signOut();

    await expect(streaming).rejects.toBeInstanceOf(StaleSessionError);
    expect(serverA.streams[0]?.request.signal.aborted).toBe(true);
    expect(account.api).toBeNull();
    expect(secureStore.values()).toEqual(["rsr_acct_b"]);
    expect(pushApi.log.at(-1)).toBe(`deactivate ${A} dev-1`);
    expect(() => account.registerPush(SESSION_ID, false)).toThrow(NoActiveAccountError);
  });

  test("a revoked refresh family on the live origin reports auth required", async () => {
    const { serverA, account, authRequired, secureStore } = setup();
    const api = await account.activate(A, { accessToken: "rsa_gone", refreshToken: "rsr_gone" });
    await expect(api.listChats()).rejects.toMatchObject({ status: 401 });
    expect(serverA.refreshCalls).toBe(1);
    expect(authRequired).toEqual([A]);
    expect(api.authState).toBe("auth_required");
    expect(secureStore.items.size).toBe(0);
  });

  test("incognito sessions never register a push device", async () => {
    const { serverA, pushApi, account } = setup();
    await account.activate(A, serverA.issue("acct_a"));
    expect((await account.registerPush(SESSION_ID, true)).kind).toBe("suppressed_incognito");
    expect(pushApi.log).toEqual([]);
  });
});
