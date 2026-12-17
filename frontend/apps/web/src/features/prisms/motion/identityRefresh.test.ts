import { describe, expect, test } from "bun:test";
import type { MotionVersionIdentityDto } from "@rantai/api-client";
import {
  createIdentityRefresher,
  engineIdentityKey,
  identityContextKey,
  identityScopeKey,
} from "./identityRefresh";
import { readyIdentity, testEngine } from "./testScenes";

const pending = (version: number): MotionVersionIdentityDto =>
  readyIdentity(version, {
    state: "pending",
    buildKey: null,
    posterSha256: null,
    proofAvailable: false,
  });

const flush = async () => {
  for (let i = 0; i < 5; i++) await Promise.resolve();
};

function deferred() {
  let resolve: ((id: MotionVersionIdentityDto) => void) | null = null;
  const promise = new Promise<MotionVersionIdentityDto>((done) => {
    resolve = done;
  });
  return {
    promise,
    resolve: (id: MotionVersionIdentityDto) => {
      resolve?.(id);
    },
  };
}

function harness(options: { maxAttempts?: number; delaysMs?: readonly number[] } = {}) {
  const timers: { run: () => void; ms: number; cancelled: boolean }[] = [];
  const snapshots: { status: string; attempts: number }[] = [];
  const loaded: MotionVersionIdentityDto[] = [];
  const refresher = createIdentityRefresher({
    maxAttempts: options.maxAttempts ?? 3,
    delaysMs: options.delaysMs ?? [10, 20],
    schedule: (run, ms) => {
      const timer = { run, ms, cancelled: false };
      timers.push(timer);
      return () => {
        timer.cancelled = true;
      };
    },
  });
  const input = (key: string, fail: (n: number) => MotionVersionIdentityDto | null) => {
    let calls = 0;
    return {
      key,
      pending: true,
      load: async () => {
        calls += 1;
        return fail(calls);
      },
      accept: (id: MotionVersionIdentityDto) => id.version === 1,
      onLoaded: (id: MotionVersionIdentityDto) => loaded.push(id),
      onSnapshot: (snap: { status: string; attempts: number }) => snapshots.push(snap),
      calls: () => calls,
    };
  };
  return { refresher, timers, snapshots, loaded, input };
}

describe("bounded saved-build identity refresh", () => {
  test("pending becomes ready on the first refresh and schedules no further work", async () => {
    const h = harness();
    const input = h.input("v1", (n) => (n === 1 ? readyIdentity(1) : pending(1)));
    h.refresher.sync(input);
    await flush();
    expect(input.calls()).toBe(1);
    expect(h.loaded.map((id) => id.state)).toEqual(["ready"]);
    expect(h.timers).toHaveLength(0);
    expect(h.refresher.snapshot()).toEqual({ status: "idle", attempts: 0 });
  });

  test("rendering refreshes are bounded, cannot spin unchanged, and manual retry restarts", async () => {
    const h = harness({ maxAttempts: 3, delaysMs: [10, 20] });
    const input = h.input("v1", () => pending(1));
    h.refresher.sync(input);
    await flush();
    expect(input.calls()).toBe(1);
    expect(h.timers.map((t) => t.ms)).toEqual([10]);
    h.timers.at(-1)?.run();
    await flush();
    expect(input.calls()).toBe(2);
    expect(h.timers.map((t) => t.ms)).toEqual([10, 20]);
    h.timers.at(-1)?.run();
    await flush();
    expect(input.calls()).toBe(3);
    expect(h.refresher.snapshot()).toEqual({ status: "exhausted", attempts: 3 });
    expect(h.timers).toHaveLength(2);
    // Syncing the same unchanged pending context after exhaustion does not spin.
    h.refresher.sync(input);
    await flush();
    expect(input.calls()).toBe(3);
    expect(h.timers).toHaveLength(2);
    // An explicit retry starts a fresh bounded attempt and can reach ready.
    let ready = false;
    const retryInput = { ...input, load: async () => (ready ? readyIdentity(1) : pending(1)) };
    h.refresher.sync(retryInput);
    h.refresher.retry();
    await flush();
    expect(h.refresher.snapshot().attempts).toBe(1);
    ready = true;
    h.timers.at(-1)?.run();
    await flush();
    expect(h.loaded.at(-1)?.state).toBe("ready");
    expect(h.refresher.snapshot()).toEqual({ status: "idle", attempts: 0 });
  });

  test("a stale response from a previous version, engine or tenant scope is ignored", async () => {
    const h = harness();
    const firstLoad = deferred();
    const secondLoad = deferred();
    const first = {
      key: identityContextKey([
        identityScopeKey({}),
        "p",
        1,
        "a".repeat(64),
        engineIdentityKey({ status: "loading" }),
      ]),
      pending: true,
      load: () => firstLoad.promise,
      accept: (id: MotionVersionIdentityDto) => id.version === 1,
      onLoaded: (id: MotionVersionIdentityDto) => h.loaded.push(id),
      onSnapshot: () => undefined,
    };
    h.refresher.sync(first);
    const second = {
      ...first,
      key: identityContextKey([
        identityScopeKey({}),
        "p",
        2,
        "b".repeat(64),
        engineIdentityKey(testEngine()),
      ]),
      load: () => secondLoad.promise,
      accept: (id: MotionVersionIdentityDto) => id.version === 2,
    };
    h.refresher.sync(second);
    firstLoad.resolve(readyIdentity(1));
    await flush();
    expect(h.loaded).toHaveLength(0);
    secondLoad.resolve(readyIdentity(2));
    await flush();
    expect(h.loaded.map((id) => id.version)).toEqual([2]);
  });

  test("a late response after the identity is no longer pending is dropped", async () => {
    const h = harness();
    const load = deferred();
    const input = {
      key: "v1",
      pending: true,
      load: () => load.promise,
      accept: () => true,
      onLoaded: (id: MotionVersionIdentityDto) => h.loaded.push(id),
      onSnapshot: () => undefined,
    };
    h.refresher.sync(input);
    h.refresher.sync({ ...input, pending: false });
    load.resolve(readyIdentity(1));
    await flush();
    expect(h.loaded).toHaveLength(0);
    expect(h.refresher.snapshot()).toEqual({ status: "idle", attempts: 0 });
  });

  test("an identity for another version is rejected and the refresh ends exhausted", async () => {
    const h = harness({ maxAttempts: 2, delaysMs: [5] });
    const input = h.input("v1", () => readyIdentity(2));
    h.refresher.sync(input);
    await flush();
    expect(h.loaded).toHaveLength(0);
    h.timers.at(-1)?.run();
    await flush();
    expect(h.loaded).toHaveLength(0);
    expect(input.calls()).toBe(2);
    expect(h.refresher.snapshot()).toEqual({ status: "exhausted", attempts: 2 });
  });

  test("dispose stops in-flight work and revive allows a strict-mode effect remount", async () => {
    const h = harness();
    const input = h.input("v1", () => pending(1));
    h.refresher.sync(input);
    await flush();
    h.refresher.dispose();
    h.timers.at(-1)?.run();
    await flush();
    expect(input.calls()).toBe(1);
    h.refresher.revive();
    h.refresher.sync(input);
    await flush();
    expect(input.calls()).toBe(2);
  });
});
