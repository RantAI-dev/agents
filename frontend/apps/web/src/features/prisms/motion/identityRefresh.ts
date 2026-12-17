// Bounded saved-build identity refresh for pending/rendering versions (re-audit N09). Responses
// from a previous version, engine, invite token or tenant scope are ignored; drafts and focus in
// the surrounding canvas are never remounted.

import type { MotionVersionIdentityDto } from "@rantai/api-client";
import { useCallback, useEffect, useRef, useState } from "react";
import type { EngineState } from "./engine";

export type IdentityRefreshStatus = "idle" | "refreshing" | "waiting" | "exhausted";

export interface IdentityRefreshSnapshot {
  status: IdentityRefreshStatus;
  attempts: number;
}

export interface IdentityRefreshControl {
  state: IdentityRefreshSnapshot;
  onRetry: () => void;
}

export const IDENTITY_REFRESH_MAX_ATTEMPTS = 4;
export const IDENTITY_REFRESH_DELAYS_MS = [1_000, 2_000, 4_000] as const;

export function isPendingIdentity(identity: MotionVersionIdentityDto | null | undefined): boolean {
  return identity?.state === "pending" || identity?.state === "rendering";
}

export interface IdentityRefreshInput {
  key: string;
  pending: boolean;
  load: () => Promise<MotionVersionIdentityDto | null | undefined>;
  accept?: ((identity: MotionVersionIdentityDto) => boolean) | undefined;
  onLoaded: (identity: MotionVersionIdentityDto) => void;
  onSnapshot: (snapshot: IdentityRefreshSnapshot) => void;
}

export interface IdentityRefresherOptions {
  maxAttempts?: number | undefined;
  delaysMs?: readonly number[] | undefined;
  schedule?: ((run: () => void, ms: number) => () => void) | undefined;
}

export interface IdentityRefresher {
  sync: (next: IdentityRefreshInput) => void;
  retry: () => void;
  dispose: () => void;
  revive: () => void;
  snapshot: () => IdentityRefreshSnapshot;
}

const defaultSchedule = (run: () => void, ms: number) => {
  const timer = setTimeout(run, ms);
  return () => clearTimeout(timer);
};

export function createIdentityRefresher(options: IdentityRefresherOptions = {}): IdentityRefresher {
  const maxAttempts = Math.max(1, options.maxAttempts ?? IDENTITY_REFRESH_MAX_ATTEMPTS);
  const delays = options.delaysMs ?? IDENTITY_REFRESH_DELAYS_MS;
  const schedule = options.schedule ?? defaultSchedule;
  let input: IdentityRefreshInput | null = null;
  let activeKey: string | null = null;
  let generation = 0;
  let attempts = 0;
  let cancelTimer: (() => void) | null = null;
  let snapshot: IdentityRefreshSnapshot = { status: "idle", attempts: 0 };
  let disposed = false;

  const emit = (next: IdentityRefreshSnapshot, force = false) => {
    if (snapshot.status === next.status && snapshot.attempts === next.attempts && !force) return;
    snapshot = next;
    if (!disposed) input?.onSnapshot(snapshot);
  };
  const clearTimer = () => {
    cancelTimer?.();
    cancelTimer = null;
  };
  const stop = () => {
    generation += 1;
    clearTimer();
    attempts = 0;
    emit({ status: "idle", attempts: 0 });
  };
  const waitThenRun = (mine: number, currentKey: string) => {
    if (attempts >= maxAttempts) {
      emit({ status: "exhausted", attempts });
      return;
    }
    const delay =
      delays.length === 0 ? 1_000 : (delays[Math.min(attempts - 1, delays.length - 1)] ?? 1_000);
    emit({ status: "waiting", attempts });
    cancelTimer = schedule(() => {
      cancelTimer = null;
      if (disposed || mine !== generation || !input || input.key !== currentKey || !input.pending) {
        return;
      }
      run();
    }, delay);
  };
  const run = () => {
    if (disposed || !input || !input.pending) return;
    const current = input;
    const mine = generation;
    attempts += 1;
    emit({ status: "refreshing", attempts });
    let pendingLoad: Promise<MotionVersionIdentityDto | null | undefined>;
    try {
      pendingLoad = current.load();
    } catch {
      pendingLoad = Promise.reject(new Error("identity_refresh_failed"));
    }
    void Promise.resolve(pendingLoad).then(
      (identity) => {
        if (
          disposed ||
          mine !== generation ||
          !input ||
          input.key !== current.key ||
          !input.pending
        ) {
          return;
        }
        if (identity && (!current.accept || current.accept(identity))) {
          current.onLoaded(identity);
          if (!isPendingIdentity(identity)) {
            attempts = 0;
            emit({ status: "idle", attempts: 0 });
            return;
          }
        }
        waitThenRun(mine, current.key);
      },
      () => {
        if (
          disposed ||
          mine !== generation ||
          !input ||
          input.key !== current.key ||
          !input.pending
        ) {
          return;
        }
        waitThenRun(mine, current.key);
      },
    );
  };
  const start = () => {
    if (disposed || !input || !input.pending) return;
    generation += 1;
    clearTimer();
    attempts = 0;
    run();
  };
  const sync = (next: IdentityRefreshInput) => {
    if (disposed) return;
    const keyChanged = activeKey !== next.key;
    input = next;
    if (keyChanged) {
      activeKey = next.key;
      generation += 1;
      clearTimer();
      attempts = 0;
      snapshot = { status: "idle", attempts: 0 };
      emit({ status: "idle", attempts: 0 }, true);
      if (next.pending) start();
      return;
    }
    if (!next.pending) {
      if (snapshot.status !== "idle" || attempts !== 0 || cancelTimer !== null) stop();
      return;
    }
    if (snapshot.status === "idle" && attempts === 0 && cancelTimer === null) start();
  };
  const retry = () => {
    if (disposed || !input || !input.pending) return;
    start();
  };
  const dispose = () => {
    if (disposed) return;
    disposed = true;
    generation += 1;
    clearTimer();
  };
  const revive = () => {
    if (!disposed) return;
    disposed = false;
    generation += 1;
    clearTimer();
    activeKey = null;
    attempts = 0;
    snapshot = { status: "idle", attempts: 0 };
  };
  return { sync, retry, dispose, revive, snapshot: () => snapshot };
}

/** Stable identity for the API object: a tenant switch or a new client is never confused. */
let nextScopeId = 0;
const scopeIds = new WeakMap<object, number>();
export function identityScopeKey(api: object | null | undefined): string {
  if (!api) return "api:none";
  let id = scopeIds.get(api);
  if (id === undefined) {
    nextScopeId += 1;
    id = nextScopeId;
    scopeIds.set(api, id);
  }
  return `api:${id}`;
}

export function engineIdentityKey(engine: EngineState): string {
  if (engine.status === "ready") {
    return `ready:${engine.engineFingerprint}:${engine.fontManifestHash}`;
  }
  if (engine.status === "failed") return `failed:${engine.code}`;
  return "loading";
}

export function identityContextKey(parts: readonly (string | number | null | undefined)[]): string {
  return parts.map((part) => (part === null || part === undefined ? "-" : String(part))).join("|");
}

export function useIdentityRefresh(input: {
  identity: MotionVersionIdentityDto | null | undefined;
  key: string;
  load: () => Promise<MotionVersionIdentityDto | null | undefined>;
  accept?: ((identity: MotionVersionIdentityDto) => boolean) | undefined;
  onLoaded: (identity: MotionVersionIdentityDto) => void;
  timing?: IdentityRefresherOptions | undefined;
}): IdentityRefreshControl {
  const [snapshot, setSnapshot] = useState<IdentityRefreshSnapshot>({
    status: "idle",
    attempts: 0,
  });
  const refresherRef = useRef<IdentityRefresher | null>(null);
  if (!refresherRef.current) refresherRef.current = createIdentityRefresher(input.timing);
  const refresher = refresherRef.current;
  const latest = useRef({ load: input.load, accept: input.accept, onLoaded: input.onLoaded });
  latest.current = { load: input.load, accept: input.accept, onLoaded: input.onLoaded };
  useEffect(() => {
    refresher.revive();
    refresher.sync({
      key: input.key,
      pending: isPendingIdentity(input.identity),
      load: () => latest.current.load(),
      accept: (identity) => (latest.current.accept ? latest.current.accept(identity) : true),
      onLoaded: (identity) => latest.current.onLoaded(identity),
      onSnapshot: setSnapshot,
    });
  });
  useEffect(() => () => refresher.dispose(), [refresher]);
  const onRetry = useCallback(() => refresher.retry(), [refresher]);
  return { state: snapshot, onRetry };
}
