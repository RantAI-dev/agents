import { describe, expect, test } from "bun:test";
import { type ServerOrigin, normalizeServerOrigin } from "../session/origin";
import { type PushDeviceApi, PushRegistry, parseNotificationPayload } from "./pushRegistry";

const A = normalizeServerOrigin("https://cloud.rantai.id");
const B = normalizeServerOrigin("https://agents.company.corp");
const TENANT = "0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
const CONV = "0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c";

function fakeApi(log: string[], opts: { failDeactivate?: number } = {}): PushDeviceApi {
  let n = 0;
  let failures = opts.failDeactivate ?? 0;
  return {
    register: async ({ origin, sessionId }) => {
      n += 1;
      const deviceId = `0193a1b2-c3d4-7e5f-8a9b-00000000000${n}`;
      log.push(`register:${origin}:${sessionId}:${deviceId.slice(-1)}`);
      return { deviceId };
    },
    deactivate: async ({ origin, deviceId }: { origin: ServerOrigin; deviceId: string }) => {
      if (failures > 0) {
        failures -= 1;
        log.push(`deactivate-failed:${deviceId.slice(-1)}`);
        throw new Error("network");
      }
      log.push(`deactivate:${origin}:${deviceId.slice(-1)}`);
    },
  };
}

const tokens = {
  getDevicePushToken: async () => ({ provider: "apns" as const, token: "apns-hex" }),
};

function payload(deviceId: string, extra: Record<string, unknown> = {}) {
  return {
    v: 1,
    kind: "run_completed",
    deviceId,
    tenantId: TENANT,
    conversationId: CONV,
    ...extra,
  };
}

describe("PushRegistry", () => {
  test("account switch atomically clears the previous session's push token", async () => {
    const log: string[] = [];
    const registry = new PushRegistry(tokens, fakeApi(log));
    const first = await registry.switchSession({ origin: A, sessionId: "s1", isIncognito: false });
    expect(first.kind).toBe("registered");
    const oldDevice = registry.registration?.deviceId ?? "";

    const second = await registry.switchSession({ origin: B, sessionId: "s2", isIncognito: false });
    expect(second.kind).toBe("registered");
    expect(log).toEqual([`register:${A}:s1:1`, `deactivate:${A}:1`, `register:${B}:s2:2`]);
    expect(registry.registration?.sessionId).toBe("s2");

    // A notification still addressed to the old session's device is dropped.
    expect(registry.accept(payload(oldDevice))).toBeNull();
    expect(registry.accept(payload(registry.registration?.deviceId ?? ""))).not.toBeNull();
  });

  test("concurrent switches are serialized: never two live registrations", async () => {
    const log: string[] = [];
    const registry = new PushRegistry(tokens, fakeApi(log));
    await Promise.all([
      registry.switchSession({ origin: A, sessionId: "s1", isIncognito: false }),
      registry.switchSession({ origin: A, sessionId: "s2", isIncognito: false }),
      registry.switchSession({ origin: B, sessionId: "s3", isIncognito: false }),
    ]);
    expect(log).toEqual([
      `register:${A}:s1:1`,
      `deactivate:${A}:1`,
      `register:${A}:s2:2`,
      `deactivate:${A}:2`,
      `register:${B}:s3:3`,
    ]);
  });

  test("sign-out deactivates and stops accepting notifications", async () => {
    const log: string[] = [];
    const registry = new PushRegistry(tokens, fakeApi(log));
    await registry.switchSession({ origin: A, sessionId: "s1", isIncognito: false });
    const device = registry.registration?.deviceId ?? "";
    await registry.signOut();
    expect(registry.registration).toBeNull();
    expect(log.at(-1)).toBe(`deactivate:${A}:1`);
    expect(registry.accept(payload(device))).toBeNull();
  });

  test("failed deactivation is retried before the next change", async () => {
    const log: string[] = [];
    const registry = new PushRegistry(tokens, fakeApi(log, { failDeactivate: 1 }));
    await registry.switchSession({ origin: A, sessionId: "s1", isIncognito: false });
    await registry.switchSession({ origin: B, sessionId: "s2", isIncognito: false });
    expect(registry.pendingDeactivations).toHaveLength(1);
    await registry.signOut();
    expect(registry.pendingDeactivations).toHaveLength(0);
    expect(log).toContain(`deactivate:${A}:1`);
    expect(log).toContain(`deactivate:${B}:2`);
  });

  test("incognito suppresses registration and display", async () => {
    const log: string[] = [];
    const registry = new PushRegistry(tokens, fakeApi(log));
    await registry.switchSession({ origin: A, sessionId: "s1", isIncognito: false });
    const device = registry.registration?.deviceId ?? "";
    registry.setIncognito(true);
    expect(registry.accept(payload(device))).toBeNull();

    const outcome = await registry.switchSession({ origin: A, sessionId: "s2", isIncognito: true });
    expect(outcome.kind).toBe("suppressed_incognito");
    expect(log.filter((l) => l.startsWith("register"))).toHaveLength(1);
  });
});

describe("parseNotificationPayload", () => {
  const device = "0193a1b2-c3d4-7e5f-8a9b-000000000001";

  test("accepts opaque IDs only", () => {
    const result = parseNotificationPayload(payload(device, { runId: TENANT }));
    expect(result.ok).toBe(true);
  });

  test.each([
    ["title", { title: "Your report is ready" }],
    ["body", { body: "Hi Budi, the Q3 numbers are..." }],
    ["text", { text: "secret" }],
    ["email", { email: "a@b.co" }],
    ["preview", { preview: "..." }],
  ])("rejects payloads with %s", (_name, extra) => {
    expect(parseNotificationPayload(payload(device, extra))).toEqual({
      ok: false,
      reason: "unknown_field",
    });
  });

  test("rejects message text smuggled into an ID field", () => {
    expect(
      parseNotificationPayload(payload(device, { conversationId: "Meeting with CFO" })),
    ).toEqual({ ok: false, reason: "bad_id" });
  });

  test("rejects unknown kinds, versions, and non-objects", () => {
    expect(parseNotificationPayload(payload(device, { kind: "chat_text" })).ok).toBe(false);
    expect(parseNotificationPayload(payload(device, { v: 2 })).ok).toBe(false);
    expect(parseNotificationPayload("hello").ok).toBe(false);
    expect(parseNotificationPayload([payload(device)]).ok).toBe(false);
    expect(parseNotificationPayload({ v: 1, kind: "mention", deviceId: device }).ok).toBe(false);
  });
});
