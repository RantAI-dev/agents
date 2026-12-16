import type { PrismCommentDto, RantaiApi } from "@rantai/api-client";
import { useEffect, useState } from "react";
import type { PendingAnchor } from "./prismComments";

export interface PrismCommentsController {
  comments: PrismCommentDto[];
  canResolve: boolean;
  currentUserId: string | null;
  busy: boolean;
  openCount: number;
  activeId: string | null;
  setActiveId: (id: string | null) => void;
  pendingAnchor: PendingAnchor | null;
  setPendingAnchor: (anchor: PendingAnchor | null) => void;
  create: (text: string, anchor: PendingAnchor | null, parentId?: string) => Promise<boolean>;
  setStatus: (commentId: string, status: "open" | "resolved") => Promise<void>;
  remove: (commentId: string) => Promise<void>;
  /** Adds or replaces one comment the caller already saved (motion roots and replies). */
  accept: (comment: PrismCommentDto) => void;
  /** Loads the list again, after a conflict or someone else's change. */
  reload: () => Promise<void>;
}

/** Loads and mutates Prism collaborative/AI-fix comments with optimistic state updates. */
export function usePrismComments(
  api: RantaiApi,
  prismId: string,
  version: number,
  onNotice: (msg: string) => void,
): PrismCommentsController {
  const [comments, setComments] = useState<PrismCommentDto[]>([]);
  const [canResolve, setCanResolve] = useState(true);
  const [currentUserId, setCurrentUserId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [pendingAnchor, setPending] = useState<PendingAnchor | null>(null);
  /** An anchor belongs to the version it was picked on, even if another is shown before posting. */
  const setPendingAnchor = (anchor: PendingAnchor | null) =>
    setPending(anchor && { ...anchor, version: anchor.version ?? version });

  useEffect(() => {
    let active = true;
    void Promise.all([
      api.listPrismComments(prismId).catch(() => null),
      api.getMe().catch(() => null),
    ]).then(([res, me]) => {
      if (!active) return;
      if (res) {
        setComments(res.data);
        setCanResolve(res.canResolve);
      }
      if (me) setCurrentUserId(me.userId);
    });
    return () => {
      active = false;
    };
  }, [api, prismId]);

  const reload = async () => {
    const res = await api.listPrismComments(prismId).catch(() => null);
    if (!res) {
      onNotice("Couldn't refresh comments.");
      return;
    }
    setComments(res.data);
    setCanResolve(res.canResolve);
  };

  const accept = (comment: PrismCommentDto) =>
    setComments((list) =>
      list.some((c) => c.id === comment.id)
        ? list.map((c) => (c.id === comment.id ? comment : c))
        : [...list, comment],
    );

  const create = async (
    text: string,
    anchor: PendingAnchor | null,
    parentId?: string,
  ): Promise<boolean> => {
    setBusy(true);
    try {
      const saved = await api.createPrismComment(prismId, {
        body: text,
        version: anchor?.version ?? version,
        ...(parentId ? { parentId } : {}),
        anchorKind: anchor?.kind ?? "general",
        anchor: (anchor?.anchor ?? {}) as Record<string, unknown>,
      });
      setComments((list) => [...list, saved]);
      setActiveId(saved.parentId ?? saved.id);
      return true;
    } catch {
      onNotice("Couldn't post comment. Try again.");
      return false;
    } finally {
      setBusy(false);
    }
  };

  const setStatus = async (commentId: string, status: "open" | "resolved") => {
    setBusy(true);
    try {
      const updated = await api.updatePrismComment(prismId, commentId, {
        status,
        ...(status === "resolved" ? { resolvedInVersion: version } : {}),
      });
      setComments((list) => list.map((c) => (c.id === commentId ? updated : c)));
    } catch {
      onNotice("Couldn't update comment status.");
    } finally {
      setBusy(false);
    }
  };

  const remove = async (commentId: string) => {
    setBusy(true);
    try {
      await api.deletePrismComment(prismId, commentId);
      setComments((list) => list.filter((c) => c.id !== commentId && c.parentId !== commentId));
      if (activeId === commentId) setActiveId(null);
    } catch {
      onNotice("Couldn't delete comment.");
    } finally {
      setBusy(false);
    }
  };

  const openCount = comments.filter((c) => !c.parentId && c.status === "open").length;
  return {
    comments,
    canResolve,
    currentUserId,
    busy,
    openCount,
    activeId,
    setActiveId,
    pendingAnchor,
    setPendingAnchor,
    create,
    setStatus,
    remove,
    accept,
    reload,
  };
}
