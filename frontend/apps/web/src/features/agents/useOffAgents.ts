import type { RantaiApi } from "@rantai/api-client";
import { useCallback, useEffect, useState } from "react";

/** The agents a person turned off for themselves, and the switch for it. */
export interface OffAgents {
  isOff: (agentId: string) => boolean;
  /** Shows the change at once and takes it back when the server refuses it. */
  set: (agentId: string, off: boolean) => void;
  /** The agent whose last change was not saved. */
  failedId: string | null;
}

export function changed(ids: ReadonlySet<string>, id: string, off: boolean): ReadonlySet<string> {
  const next = new Set(ids);
  if (off) next.add(id);
  else next.delete(id);
  return next;
}

/** `null` until the choices are known: a switch drawn before that could show the wrong side. */
export function useOffAgents(api: RantaiApi): OffAgents | null {
  const [ids, setIds] = useState<ReadonlySet<string> | null>(null);
  const [failedId, setFailedId] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    api.listOffAgents().then(
      (r) => active && setIds(new Set(r.agentIds)),
      () => undefined,
    );
    return () => {
      active = false;
    };
  }, [api]);

  const set = useCallback(
    (id: string, off: boolean) => {
      const show = (value: boolean) => setIds((now) => now && changed(now, id, value));
      show(off);
      setFailedId(null);
      (off ? api.turnAgentOff(id) : api.turnAgentOn(id)).catch(() => {
        show(!off);
        setFailedId(id);
      });
    },
    [api],
  );

  return ids ? { isOff: (id) => ids.has(id), set, failedId } : null;
}

/** The switch for the agent that gave an answer; none for Just Chat, which is always on. */
export function offSwitchFor(off: OffAgents | null, agentId: string, justChatId?: string) {
  if (!off || agentId === justChatId) return {};
  return {
    off: off.isOff(agentId),
    offFailed: off.failedId === agentId,
    onSetOff: (value: boolean) => off.set(agentId, value),
  };
}
