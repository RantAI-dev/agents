import { describe, expect, test } from "bun:test";
import type { ChatSessionDto } from "@rantai/api-client";
import { AccountSession } from "../api/accountSession";
import {
  FakeRantaiServer,
  MemorySecureStore,
  SESSION_ID,
  deferred,
} from "../api/testing/fakeServer";
import { PushRegistry } from "../push/pushRegistry";
import type { FetchFn } from "../session/tokenStore";
import { colors } from "../theme/tokens";
import { ChatListController } from "./chatScreens";
import { Navigator } from "./navigation";
import { CONTENT_ORIGIN, PRISM_ID, RecordingPushApi, ScreenRoutes } from "./testing/screenServer";
import {
  InvalidProjectNameError,
  PrismViewerController,
  ProjectsScreenController,
  SettingsScreenController,
} from "./workspaceScreens";

const A = "https://cloud.rantai.id";
const B = "https://agents.company.corp";
const AT = "2026-11-28T08:30:00.000Z";

function chat(id: string): ChatSessionDto {
  return {
    id,
    title: id,
    isIncognito: false,
    routingMode: "fixed",
    createdAt: AT,
    updatedAt: AT,
    projectId: null,
  };
}

async function world() {
  const a = new ScreenRoutes(new FakeRantaiServer(A));
  const b = new ScreenRoutes(new FakeRantaiServer(B));
  const fetch: FetchFn = (req, init) => (new URL(req.url).origin === B ? b : a).fetch(req, init);
  const pushApi = new RecordingPushApi();
  const push = new PushRegistry(
    { getDevicePushToken: async () => ({ provider: "fcm", token: "t" }) },
    pushApi,
  );
  const account = new AccountSession({ secureStore: new MemorySecureStore(), fetch, push });
  await account.activate(A, a.server.issue("acct_a"));
  return { a, b, push, pushApi, account, source: () => account.api };
}

describe("ProjectsScreenController", () => {
  test("lists, creates, and deletes; a refused delete restores the row", async () => {
    const { a, source } = await world();
    const projects = new ProjectsScreenController(source);
    await projects.load();
    expect(projects.state.items.map((p) => p.name)).toEqual(["Ops"]);
    await expect(projects.create("   ")).rejects.toBeInstanceOf(InvalidProjectNameError);
    const created = await projects.create(" Launch ", "Q4");
    expect(created.name).toBe("Launch");
    expect(a.projects[0]?.description).toBe("Q4");
    expect(projects.state.items.map((p) => p.name)).toEqual(["Launch", "Ops"]);
    await projects.remove(created.id);
    expect(projects.state.items.map((p) => p.name)).toEqual(["Ops"]);
    a.deleteStatus = 404;
    const ops = projects.state.items[0]?.id ?? "";
    await expect(projects.remove(ops)).rejects.toThrow();
    expect(projects.state.items.map((p) => p.name)).toEqual(["Ops"]);
  });
});

describe("PrismViewerController", () => {
  test("arms the guard: content-origin loads pass, everything else is blocked", async () => {
    const { a, source } = await world();
    const copied: string[] = [];
    const viewer = new PrismViewerController({
      source,
      contentOrigin: CONTENT_ORIGIN,
      clipboard: { setString: async (v) => void copied.push(v) },
      now: () => 1_000_000,
    });
    expect(viewer.shouldStartLoad({ url: a.previewUrl })).toBe(false); // nothing armed yet
    expect(await viewer.open(PRISM_ID)).toBe("ready");
    expect(viewer.state.webView?.source.uri).toBe(a.previewUrl);
    expect(viewer.state.webView?.sharedCookiesEnabled).toBe(false);
    expect(viewer.state.title).toBe("Q3");
    expect(viewer.shouldStartLoad({ url: `${CONTENT_ORIGIN}/p/${PRISM_ID}/v/3/app.js` })).toBe(
      true,
    );
    for (const url of [
      "https://evil.example/phish",
      `${A}/v1/me/capabilities`,
      "id.rantai.agents://callback?code=x",
      "intent://scan#Intent;end",
      "javascript:alert(1)",
      "file:///etc/passwd",
      `https://user@${CONTENT_ORIGIN.slice(8)}/p`,
      `${CONTENT_ORIGIN}.evil.example/p`,
    ]) {
      expect(viewer.shouldStartLoad({ url })).toBe(false);
    }
    expect(viewer.isPreviewExpired()).toBe(false);
    expect(await viewer.copyShareLink()).toBe("https://cloud.rantai.id/share/t");
    expect(copied).toEqual(["https://cloud.rantai.id/share/t"]);
  });

  test("a preview URL off the content origin never reaches the WebView", async () => {
    const { a, source } = await world();
    a.previewUrl = "https://evil.example/p?sig=abc";
    const viewer = new PrismViewerController({ source, contentOrigin: CONTENT_ORIGIN });
    expect(await viewer.open(PRISM_ID)).toBe("blocked");
    expect(viewer.state.webView).toBeNull();
    expect(viewer.shouldStartLoad({ url: a.previewUrl })).toBe(false);
    expect(await viewer.copyShareLink()).toBeNull();
  });
});

describe("SettingsScreenController", () => {
  test("theme switch maps to the shared tokens", async () => {
    const { account } = await world();
    const settings = new SettingsScreenController({ account, platform: "ios", edition: "cloud" });
    expect(settings.state.theme.colors).toBe(colors.dark);
    settings.toggleTheme();
    expect(settings.state.theme.scheme).toBe("light");
    expect(settings.state.theme.colors).toBe(colors.light);
    expect(settings.state.theme.radius.md).toBe(8);
    expect(settings.state.theme.fonts.sans).toBe("Geist");
  });

  test("push registers to the live session and deregisters on disable", async () => {
    const { account, push, pushApi } = await world();
    const settings = new SettingsScreenController({
      account,
      push,
      platform: "android",
      edition: "cloud",
    });
    expect(await settings.enablePush(SESSION_ID)).toBe("registered");
    expect(await settings.enablePush(SESSION_ID, true)).toBe("suppressed_incognito");
    expect(await settings.enablePush(SESSION_ID)).toBe("registered");
    await settings.disablePush();
    expect(settings.state.push).toBe("off");
    expect(push.registration).toBeNull();
    expect(pushApi.log).toEqual([
      `register ${A} dev-1`,
      `deactivate ${A} dev-1`,
      `register ${A} dev-2`,
      `deactivate ${A} dev-2`,
    ]);
  });

  test("purchase links follow the IAP rules per platform and edition", async () => {
    const { account } = await world();
    const checkout = "https://app.midtrans.com/snap/v2/vtweb/x";
    const ios = new SettingsScreenController({ account, platform: "ios", edition: "cloud" });
    const android = new SettingsScreenController({
      account,
      platform: "android",
      edition: "cloud",
    });
    const onprem = new SettingsScreenController({
      account,
      platform: "android",
      edition: "onprem",
    });
    expect(ios.canOpenLink(checkout)).toBe(false);
    expect(ios.canOpenLink("/billing/topup")).toBe(false);
    expect(ios.state.billing.showCreditBalance).toBe(true);
    expect(android.canOpenLink(checkout)).toBe(true);
    expect(onprem.canOpenLink(checkout)).toBe(false);
    expect(ios.canOpenLink("https://cloud.rantai.id/help")).toBe(true);
  });

  test("account switch wipes the previous user's chats and push before B is live", async () => {
    const { a, b, account, push, pushApi, source } = await world();
    a.server.chats.push(chat("chat-of-a"));
    b.server.chats.push(chat("chat-of-b"));
    const list = new ChatListController(source);
    const nav = new Navigator();
    nav.signedIn();
    nav.push({ name: "chat_thread", chatId: "chat-of-a" });
    const settings = new SettingsScreenController({
      account,
      push,
      platform: "ios",
      edition: "cloud",
      navigator: nav,
      scoped: [list],
    });
    await list.load();
    expect(list.state.items.map((c) => c.id)).toEqual(["chat-of-a"]);
    await settings.enablePush(SESSION_ID);
    const oldApi = account.api;

    // A refresh for A is still in flight when the user switches.
    const gate = deferred();
    a.server.responseGate = gate.promise;
    const late = list.refresh();
    await settings.switchAccount(B, b.server.issue("acct_b"));
    expect(list.state.items).toEqual([]);
    expect(oldApi?.isClosed).toBe(true);
    expect(push.registration).toBeNull();
    expect(pushApi.log).toEqual([`register ${A} dev-1`, `deactivate ${A} dev-1`]);
    expect(settings.state.push).toBe("off");
    expect(nav.state.stack).toEqual([{ name: "chats" }]);
    gate.resolve();
    await late;
    expect(list.state.items).toEqual([]);

    await list.load();
    expect(list.state.items.map((c) => c.id)).toEqual(["chat-of-b"]);
    const bReq = b.server.requestsTo("/v1/chats")[0];
    expect(bReq?.authorization).toBe("Bearer rsa_acct_b");
    await settings.signOut();
    expect(list.state.items).toEqual([]);
    expect(nav.route).toEqual({ name: "login" });
    expect(account.api).toBeNull();
  });
});
