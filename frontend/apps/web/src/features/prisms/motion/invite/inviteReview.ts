// A personal invite's review (spec §5, §7): the review store, player and composer of the member
// canvas, bound to the invite token instead of a session. The token reaches one version only;
// there is no version list, proposal, export or edit behind it.

import type {
  InviteMotionDto,
  PrismCommentDto,
  PrismVersionDto,
  RantaiApi,
} from "@rantai/api-client";
import { useCallback, useEffect, useState } from "react";
import type { PrismCommentsController } from "../../usePrismComments";
import type { MotionMedia } from "../useMotionStage";

/** The token from `/review#<token>`, if it has the shape the server accepts. */
export function readInviteToken(hash: string): string | null {
  const token = hash.replace(/^#/, "");
  return /^[A-Za-z0-9_-]{1,128}$/.test(token) ? token : null;
}

/** A short, stable name for the invite's local drafts that does not store the token itself. */
export function inviteDraftScope(token: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < token.length; i++) {
    h ^= token.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return `invite-${(h >>> 0).toString(36)}`;
}

/**
 * The member API with its comment writes routed through the invite. The review store only posts
 * roots and replies here; with no edit access it never reaches proposals, edits or re-pins.
 */
export function inviteReviewApi(api: RantaiApi, token: string): RantaiApi {
  return {
    ...api,
    createPrismComment: (_prismId, body, idempotencyKey) =>
      api.createInviteComment(token, body, idempotencyKey),
  };
}

export function inviteMedia(api: RantaiApi, token: string, version: number): MotionMedia {
  return {
    posterUrl: api.inviteMotionPosterUrl(token),
    still: (assetId) => api.inviteMotionStill(token, assetId),
    frameProof: (frame, signal) => api.inviteMotionFrameProof(token, version, frame, signal),
  };
}

/** The invited version as the review store reads versions: one, and only its scene. */
export function inviteVersion(invite: InviteMotionDto): PrismVersionDto {
  return {
    id: `invite-v${invite.version}`,
    version: invite.version,
    bodyContent: invite.body,
    contentSha256: invite.motionIdentity?.sourceSha256 ?? "",
    manifestObjectKey: "",
    createdAt: "",
    motionIdentity: invite.motionIdentity,
  };
}

const MAX_PAGES = 20;

/** Every thread of the invited version, page by page; the server caps a page at 100 roots. */
export async function loadInviteComments(api: RantaiApi, token: string) {
  const all: PrismCommentDto[] = [];
  let cursor: string | null | undefined = null;
  for (let page = 0; page < MAX_PAGES; page++) {
    const res = await api.listInviteComments(token, cursor);
    all.push(...res.data);
    cursor = res.nextCursor;
    if (!cursor) break;
  }
  return all;
}

const noWrite = async () => undefined;

/** The comment list the review store reads, kept for one invite; guests never resolve or delete. */
export function useInviteComments(
  api: RantaiApi,
  token: string,
  onNotice: (message: string) => void,
): PrismCommentsController & { failed: boolean } {
  const [comments, setComments] = useState<PrismCommentDto[]>([]);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);

  const reload = useCallback(async () => {
    try {
      setComments(await loadInviteComments(api, token));
      setFailed(false);
    } catch {
      setFailed(true);
      onNotice("Couldn't load the comments.");
    }
  }, [api, token, onNotice]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const accept = (comment: PrismCommentDto) =>
    setComments((list) =>
      list.some((c) => c.id === comment.id)
        ? list.map((c) => (c.id === comment.id ? comment : c))
        : [...list, comment],
    );

  return {
    comments,
    canResolve: false,
    currentUserId: null,
    busy: false,
    openCount: comments.filter((c) => !c.parentId && c.status === "open").length,
    activeId,
    setActiveId,
    pendingAnchor: null,
    setPendingAnchor: () => undefined,
    create: async () => false,
    setStatus: noWrite,
    remove: noWrite,
    accept,
    reload,
    failed,
  };
}
