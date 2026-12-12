import type { RantaiApi } from "@rantai/api-client";
import { useEffect, useMemo, useSyncExternalStore } from "react";
import { OffAgentsStore } from "./offAgentsStore";

const RETRY_MS = [1_000, 4_000, 15_000];

/** The agents a person turned off for themselves, and the switch for it. */
export interface OffAgents {
  isOff: (agentId: string) => boolean;
  /** Shows the change at once and takes it back when the server refuses it. */
  set: (agentId: string, off: boolean) => void;
  /** The agent whose last change was not saved. */
  failedId: string | null;
}

/** `null` until the choices are known: a switch drawn before that could show the wrong side. */
export function useOffAgents(api: RantaiApi): OffAgents | null {
  const store = useMemo(() => new OffAgentsStore(api), [api]);
  const { ids, failedId } = useSyncExternalStore(store.subscribe, store.get, store.get);

  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const load = async (attempt: number) => {
      clearTimeout(timer);
      const read = await store.load();
      const wait = RETRY_MS[attempt];
      clearTimeout(timer);
      if (!read && wait !== undefined && !stopped) {
        timer = setTimeout(() => void load(attempt + 1), wait);
      }
    };
    void load(0);
    // Another tab or device may have changed them.
    const onFocus = () => void load(0);
    globalThis.addEventListener("focus", onFocus);
    return () => {
      stopped = true;
      clearTimeout(timer);
      globalThis.removeEventListener("focus", onFocus);
    };
  }, [store]);

  return useMemo(
    () => (ids ? { isOff: (id) => ids.has(id), set: store.set, failedId } : null),
    [ids, failedId, store],
  );
}

/** The switch for the agent that gave an answer; none for Just Chat, which is always on. */
export function offSwitchFor(
  off: OffAgents | null,
  agentId: string,
  justChatId: string | undefined,
) {
  // Until the agents are loaded nobody knows which one is Just Chat.
  if (!off || !justChatId || agentId === justChatId) return {};
  return {
    off: off.isOff(agentId),
    offFailed: off.failedId === agentId,
    onSetOff: (value: boolean) => off.set(agentId, value),
  };
}
