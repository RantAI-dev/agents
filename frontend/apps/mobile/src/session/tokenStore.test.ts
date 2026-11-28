import { describe, expect, test } from "bun:test";
import { InvalidOriginError, type ServerOrigin, normalizeServerOrigin } from "./origin";
import {
  ACCESS_TOKEN_TTL_MS,
  OriginSessionStore,
  type RefreshOutcome,
  type SecureStoreAdapter,
  type SecureStoreOptions,
  SessionRegistry,
  TokenFormatError,
  withBearerRefresh,
} from "./tokenStore";

const SERVER_A = "https://cloud.rantai.id";
const SERVER_B = "https://agents.company.corp";

class RecordingSecureStore implements SecureStoreAdapter {
  readonly items = new Map<string, string>();
  readonly writes: Array<{ key: string; value: string; options: SecureStoreOptions }> = [];

  async getItem(key: string, options: SecureStoreOptions): Promise<string | null> {
    return this.items.get(`${options.keychainService}|${key}`) ?? null;
  }
  async setItem(key: string, value: string, options: SecureStoreOptions): Promise<void> {
    this.writes.push({ key, value, options });
    this.items.set(`${options.keychainService}|${key}`, value);
  }
  async deleteItem(key: string, options: SecureStoreOptions): Promise<void> {
    this.items.delete(`${options.keychainService}|${key}`);
  }
}

function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

describe("normalizeServerOrigin", () => {
  test("canonicalizes case and default port", () => {
    expect(normalizeServerOrigin("HTTPS://Cloud.RantAI.id:443/")).toBe(SERVER_A as ServerOrigin);
  });

  test.each([
    "http://cloud.rantai.id",
    "https://cloud.rantai.id/v1",
    "https://cloud.rantai.id?x=1",
    "https://user:pw@cloud.rantai.id",
    "cloud.rantai.id",
    "rantai://cloud",
  ])("rejects %s", (input) => {
    expect(() => normalizeServerOrigin(input)).toThrow(InvalidOriginError);
  });

  test("allows plain http only for loopback dev servers", () => {
    expect(normalizeServerOrigin("http://127.0.0.1:8080")).toBe(
      "http://127.0.0.1:8080" as ServerOrigin,
    );
  });
});

describe("OriginSessionStore", () => {
  const rotated = (n: number): RefreshOutcome => ({
    kind: "rotated",
    pair: { accessToken: `rsa_new_${n}`, refreshToken: `rsr_new_${n}` },
  });

  test("Server A credentials cannot be read under Server B origin", async () => {
    const secureStore = new RecordingSecureStore();
    const seenOrigins: string[] = [];
    const registry = new SessionRegistry({
      secureStore,
      refresh: async (origin) => {
        seenOrigins.push(origin);
        return rotated(1);
      },
    });
    const a = registry.forOrigin(SERVER_A);
    await a.setSession({ accessToken: "rsa_a", refreshToken: "rsr_a" });

    const b = registry.forOrigin(SERVER_B);
    expect(b).not.toBe(a);
    expect(await b.hasStoredSession()).toBe(false);
    expect(b.peekAccessToken()).toBeNull();
    expect(await b.getAccessToken()).toBeNull();
    expect(seenOrigins).toEqual([]);

    // A fresh store for B over the same keychain still sees nothing of A.
    const bAgain = new OriginSessionStore({
      origin: SERVER_B,
      secureStore,
      refresh: async () => rotated(2),
    });
    expect(await bAgain.hasStoredSession()).toBe(false);

    // Signing out of B leaves A untouched.
    await b.signOut();
    expect(await a.hasStoredSession()).toBe(true);
    expect(registry.forOrigin("HTTPS://CLOUD.RANTAI.ID")).toBe(a);
  });

  test("both the SecureStore key and the keychain service are origin-scoped", async () => {
    const secureStore = new RecordingSecureStore();
    const registry = new SessionRegistry({ secureStore, refresh: async () => rotated(1) });
    await registry.forOrigin(SERVER_A).setSession({ accessToken: "rsa_a", refreshToken: "rsr_a" });
    await registry.forOrigin(SERVER_B).setSession({ accessToken: "rsa_b", refreshToken: "rsr_b" });
    const [a, b] = secureStore.writes;
    // Each dimension alone must separate origins: some platforms ignore one of them.
    expect(a?.key).not.toBe(b?.key);
    expect(a?.options.keychainService).not.toBe(b?.options.keychainService);
  });

  test("access token never touches SecureStore; refresh token uses device-only accessibility", async () => {
    const secureStore = new RecordingSecureStore();
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore,
      refresh: async () => rotated(1),
    });
    await store.setSession({ accessToken: "rsa_secret_access", refreshToken: "rsr_r1" });
    await store.refreshOnce();

    expect(secureStore.writes.map((w) => w.value)).toEqual(["rsr_r1", "rsr_new_1"]);
    for (const write of secureStore.writes) {
      expect(write.value.startsWith("rsa_")).toBe(false);
      expect(write.key).toMatch(/^[A-Za-z0-9._-]+$/);
      expect(write.options.keychainAccessible).toBe("WHEN_UNLOCKED_THIS_DEVICE_ONLY");
    }
    for (const value of secureStore.items.values()) expect(value).not.toContain("rsa_");
    expect(store.peekAccessToken()).toBe("rsa_new_1");
  });

  test("rejects token-type confusion", async () => {
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore: new RecordingSecureStore(),
      refresh: async () => rotated(1),
    });
    await expect(store.setSession({ accessToken: "rsr_x", refreshToken: "rsr_y" })).rejects.toThrow(
      TokenFormatError,
    );
    await expect(store.setSession({ accessToken: "rsa_x", refreshToken: "rsa_y" })).rejects.toThrow(
      TokenFormatError,
    );
  });

  test("expired access token in RAM triggers refresh", async () => {
    let now = 1_000_000;
    let calls = 0;
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore: new RecordingSecureStore(),
      now: () => now,
      refresh: async () => {
        calls += 1;
        return rotated(calls);
      },
    });
    await store.setSession({ accessToken: "rsa_old", refreshToken: "rsr_old" });
    expect(await store.getAccessToken()).toBe("rsa_old");
    now += ACCESS_TOKEN_TTL_MS;
    expect(await store.getAccessToken()).toBe("rsa_new_1");
    expect(calls).toBe(1);
  });

  test("revoked family wipes the stored refresh token", async () => {
    const secureStore = new RecordingSecureStore();
    const signedOut: string[] = [];
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore,
      refresh: async () => ({ kind: "revoked" }),
      onSignedOut: (o) => signedOut.push(o),
    });
    await store.setSession({ accessToken: "rsa_a", refreshToken: "rsr_a" });
    await expect(store.refreshOnce()).rejects.toThrow("revoked");
    expect(await store.hasStoredSession()).toBe(false);
    expect(store.peekAccessToken()).toBeNull();
    expect(signedOut).toEqual([SERVER_A]);
  });

  test("sign-out during an in-flight refresh does not resurrect the session", async () => {
    const gate = deferred<RefreshOutcome>();
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore: new RecordingSecureStore(),
      refresh: () => gate.promise,
    });
    await store.setSession({ accessToken: "rsa_a", refreshToken: "rsr_a" });
    const pending = store.refreshOnce();
    await store.signOut();
    gate.resolve(rotated(9));
    await expect(pending).rejects.toThrow();
    expect(await store.hasStoredSession()).toBe(false);
    expect(store.peekAccessToken()).toBeNull();
  });
});

describe("withBearerRefresh", () => {
  test("10 concurrent 401 responses coalesce into one refresh call", async () => {
    const gate = deferred<void>();
    let refreshCalls = 0;
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore: new RecordingSecureStore(),
      refresh: async (origin, refreshToken) => {
        refreshCalls += 1;
        expect(origin).toBe(SERVER_A as ServerOrigin);
        expect(refreshToken).toBe("rsr_old");
        await gate.promise;
        return { kind: "rotated", pair: { accessToken: "rsa_fresh", refreshToken: "rsr_fresh" } };
      },
    });
    await store.setSession({ accessToken: "rsa_stale", refreshToken: "rsr_old" });

    const seen: string[] = [];
    let unauthorized = 0;
    const fetchFn = withBearerRefresh(store, async (req) => {
      const auth = req.headers.get("Authorization") ?? "";
      seen.push(auth);
      if (auth === "Bearer rsa_stale") {
        unauthorized += 1;
        if (unauthorized === 10) gate.resolve();
        return new Response(null, { status: 401 });
      }
      return new Response(await req.text(), { status: 200 });
    });

    const responses = await Promise.all(
      Array.from({ length: 10 }, (_, i) =>
        fetchFn(new Request(`${SERVER_A}/v1/conversations`, { method: "POST", body: `req-${i}` })),
      ),
    );

    expect(refreshCalls).toBe(1);
    expect(responses.map((r) => r.status)).toEqual(Array(10).fill(200));
    expect(await Promise.all(responses.map((r) => r.text()))).toEqual(
      Array.from({ length: 10 }, (_, i) => `req-${i}`),
    );
    expect(seen.filter((h) => h === "Bearer rsa_fresh")).toHaveLength(10);
  });

  test("a 401 arriving after another caller rotated reuses the new token without refreshing", async () => {
    let refreshCalls = 0;
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore: new RecordingSecureStore(),
      refresh: async () => {
        refreshCalls += 1;
        return { kind: "rotated", pair: { accessToken: "rsa_2", refreshToken: "rsr_2" } };
      },
    });
    await store.setSession({ accessToken: "rsa_1", refreshToken: "rsr_1" });
    await store.refreshOnce();
    expect(await store.refreshOnce("rsa_1")).toBe("rsa_2");
    expect(refreshCalls).toBe(1);
  });

  test("never sends a server's bearer token to another origin", async () => {
    const store = new OriginSessionStore({
      origin: SERVER_A,
      secureStore: new RecordingSecureStore(),
      refresh: async () => ({ kind: "revoked" }),
    });
    await store.setSession({ accessToken: "rsa_a", refreshToken: "rsr_a" });
    const seen: Array<string | null> = [];
    const fetchFn = withBearerRefresh(store, async (req) => {
      seen.push(req.headers.get("Authorization"));
      return new Response(null, { status: 200 });
    });
    await fetchFn(new Request(`${SERVER_B}/v1/me`, { headers: { Authorization: "Bearer rsa_a" } }));
    expect(seen).toEqual([null]);
  });
});
