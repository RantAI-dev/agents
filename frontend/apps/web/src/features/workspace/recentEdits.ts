import { useState } from "react";
import type { RantaiApi } from "../../lib/api";
import type { RecentChat } from "./data";

/**
 * Optimistic rename and delete for Recents: a rename shows at once and rolls back if the server
 * refuses; a delete hides the chat only after the server confirms it.
 */
export function useRecentEdits(api: RantaiApi) {
  const [renamed, setRenamed] = useState<Record<string, string>>({});
  const [deleted, setDeleted] = useState<ReadonlySet<string>>(new Set());

  const apply = (recents: readonly RecentChat[]): RecentChat[] =>
    recents
      .filter((r) => !deleted.has(r.id))
      .map((r) => (renamed[r.id] ? { ...r, title: renamed[r.id] ?? r.title } : r));

  const rename = async (id: string, title: string) => {
    const before = renamed[id];
    setRenamed((map) => ({ ...map, [id]: title }));
    try {
      await api.updateChat(id, { title });
    } catch {
      setRenamed((map) => {
        const { [id]: _, ...rest } = map;
        return before ? { ...rest, [id]: before } : rest;
      });
    }
  };

  /** Resolves to whether the chat is gone, so the caller can tidy what else showed it. */
  const remove = async (id: string): Promise<boolean> => {
    try {
      await api.deleteChat(id);
    } catch {
      return false;
    }
    setDeleted((set) => new Set(set).add(id));
    return true;
  };

  return { apply, rename, remove };
}
