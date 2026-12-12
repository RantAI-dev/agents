import { ApiRequestError, NETWORK_ERROR_MESSAGE } from "@rantai/api-client";
import { useCallback, useEffect, useRef, useState } from "react";

/** Why live data is missing, collapsed to what the UI words differently. */
export type LoadFailure = "signed-out" | "forbidden" | "offline" | "failed";

export type Resource<T> =
  | { kind: "loading" }
  | { kind: "ready"; data: T }
  | { kind: "error"; reason: LoadFailure; message: string };

export function failureOf(err: unknown): { reason: LoadFailure; message: string } {
  if (err instanceof ApiRequestError) {
    if (err.isUnauthenticated) return { reason: "signed-out", message: err.message };
    if (err.isForbidden) return { reason: "forbidden", message: err.message };
    if (err.isNetwork) return { reason: "offline", message: err.message };
    return { reason: "failed", message: err.message };
  }
  return { reason: "offline", message: NETWORK_ERROR_MESSAGE };
}

/** Runs a loader once and turns its outcome into a `Resource`; never rejects. */
export async function settle<T>(load: () => Promise<T>): Promise<Resource<T>> {
  try {
    return { kind: "ready", data: await load() };
  } catch (err) {
    return { kind: "error", ...failureOf(err) };
  }
}

/** Loads on mount (and when `key` changes); `reload` re-runs it after a mutation. */
export function useResource<T, K = null>(
  load: (key: K) => Promise<T>,
  key: K,
): [Resource<T>, () => void] {
  const [state, setState] = useState<Resource<T>>({ kind: "loading" });
  const loadRef = useRef(load);
  loadRef.current = load;
  const keyRef = useRef(key);
  keyRef.current = key;
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    let active = true;
    void settle(() => loadRef.current(key)).then((next) => {
      if (active) setState(next);
    });
    return () => {
      active = false;
      mounted.current = false;
    };
  }, [key]);

  const reload = useCallback(() => {
    const asked = keyRef.current;
    void settle(() => loadRef.current(asked)).then((next) => {
      if (mounted.current && keyRef.current === asked) setState(next);
    });
  }, []);
  return [state, reload];
}

/** Human copy for an unavailable resource, shared by every live pane. */
export function failureCopy(reason: LoadFailure): string {
  switch (reason) {
    case "signed-out":
      return "Sign in to see this.";
    case "forbidden":
      return "You don't have access to this.";
    case "offline":
      return "We couldn't reach the server. Try again in a moment.";
    case "failed":
      return "Something went wrong loading this.";
  }
}
