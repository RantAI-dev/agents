import type { components, paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";

type OpenApiClient = ReturnType<typeof createClient<paths>>;
type Schemas = components["schemas"];

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

const key = (idempotencyKey: string) => ({ headers: { "Idempotency-Key": idempotencyKey } });

/**
 * A Motion invite as its token reveals it: the invited version's scene and nothing newer. Served
 * by the public invite router, outside the OpenAPI spec, so typed here.
 */
export interface InviteMotionDto {
  title: string;
  version: number;
  /** The saved scene JSON of the invited version. */
  body: string;
  invitedEmail: string;
  /** The invited version's trustworthy saved-build identity. */
  motionIdentity: components["schemas"]["MotionVersionIdentityDto"];
}

/** The file name the server put in `Content-Disposition`, or a safe default. */
function attachmentName(header: string | null, fallback: string): string {
  const match = header ? /filename="?([^";]+)"?/i.exec(header) : null;
  return match?.[1]?.trim() || fallback;
}

/**
 * Motion edit proposals (spec §6) and a version's server-normalized media (§7.5). Creating and
 * accepting a proposal carry an `Idempotency-Key`, so a retried click returns the same outcome.
 */
export function createMotionMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
  raw: (path: string, init?: RequestInit) => Promise<Response>,
  url: (path: string) => string,
) {
  const one = (id: string, proposalId: string) => ({ params: { path: { id, proposalId } } });
  const invite = (token: string, rest: string) => `/s/invite/${encodeURIComponent(token)}${rest}`;
  const media = (id: string, version: number) =>
    `/v1/prisms/${encodeURIComponent(id)}/versions/${encodeURIComponent(String(version))}/motion`;
  return {
    createMotionProposal: (
      id: string,
      body: Schemas["CreateMotionProposalRequest"],
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/prisms/{id}/motion/proposals", {
          params: { path: { id } },
          body,
          ...key(idempotencyKey),
        }),
      ),
    getMotionProposal: (id: string, proposalId: string) =>
      unwrap(client.GET("/v1/prisms/{id}/motion/proposals/{proposalId}", one(id, proposalId))),
    acceptMotionProposal: (
      id: string,
      proposalId: string,
      body: Schemas["AcceptMotionProposalRequest"],
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/prisms/{id}/motion/proposals/{proposalId}/accept", {
          ...one(id, proposalId),
          body,
          ...key(idempotencyKey),
        }),
      ),
    discardMotionProposal: (id: string, proposalId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/prisms/{id}/motion/proposals/{proposalId}", one(id, proposalId)),
      ),
    /** The version's poster, rendered by the native engine; for an `<img>` while the player loads. */
    motionPosterUrl: (id: string, version: number) => url(`${media(id, version)}/poster`),
    /** One asset of a version as the server's normalized PNG; the browser never decodes film pixels. */
    motionStill: async (id: string, version: number, assetId: string) => {
      const res = await raw(`${media(id, version)}/stills/${encodeURIComponent(assetId)}`, {
        headers: { Accept: "image/png" },
      });
      return new Uint8Array(await res.arrayBuffer());
    },

    // Storyboards: the editable checkpoint a chat turn saves before a film is built (§3).
    listMotionStoryboards: (chatId: string, messageId: string) =>
      unwrap(
        client.GET("/v1/chats/{id}/motion/storyboards", {
          params: { path: { id: chatId }, query: { messageId } },
        }),
      ),
    getMotionStoryboard: (chatId: string, storyboardId: string) =>
      unwrap(
        client.GET("/v1/chats/{id}/motion/storyboards/{storyboardId}", {
          params: { path: { id: chatId, storyboardId } },
        }),
      ),
    /** Full replacement; `expectedRevision` makes a stale tab fail with `prism_conflict`. */
    updateMotionStoryboard: (
      chatId: string,
      storyboardId: string,
      body: Schemas["UpdateMotionStoryboardRequest"],
    ) =>
      unwrap(
        client.PUT("/v1/chats/{id}/motion/storyboards/{storyboardId}", {
          params: { path: { id: chatId, storyboardId } },
          body,
        }),
      ),
    draftMotionStoryboard: (
      chatId: string,
      storyboardId: string,
      expectedRevision: number,
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/chats/{id}/motion/storyboards/{storyboardId}/draft", {
          params: {
            path: { id: chatId, storyboardId },
            header: { "Idempotency-Key": idempotencyKey },
          },
          body: { expectedRevision },
        }),
      ),

    // MP4 export jobs of one saved version (§7). Review marks are never part of the render.
    createMotionExport: (
      id: string,
      version: number,
      body: Schemas["CreateMotionExportRequest"],
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/prisms/{id}/versions/{version}/exports", {
          params: { path: { id, version } },
          body,
          ...key(idempotencyKey),
        }),
      ),
    /** The caller's own uncancelled export requests on a Prism, newest first. */
    listMotionExports: (
      id: string,
      query: { version?: number; limit?: number; cursor?: string | null } = {},
    ) =>
      unwrap(
        client.GET("/v1/prisms/{id}/exports", {
          params: {
            path: { id },
            query: {
              ...(query.version === undefined ? {} : { version: query.version }),
              ...(query.limit === undefined ? {} : { limit: query.limit }),
              ...(query.cursor ? { cursor: query.cursor } : {}),
            },
          },
        }),
      ),
    getMotionExport: (id: string, jobId: string) =>
      unwrap(client.GET("/v1/prisms/{id}/exports/{jobId}", { params: { path: { id, jobId } } })),
    cancelMotionExport: (id: string, jobId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/prisms/{id}/exports/{jobId}", { params: { path: { id, jobId } } }),
      ),
    // Personal invite review (§5, §7): every call is scoped by the token to the invited version.
    getInviteMotion: async (token: string): Promise<InviteMotionDto> =>
      (await (await raw(invite(token, "/motion"))).json()) as InviteMotionDto,
    listInviteComments: async (
      token: string,
      cursor?: string | null,
    ): Promise<Schemas["PrismCommentsResponse"]> => {
      const query = cursor ? `?limit=100&cursor=${encodeURIComponent(cursor)}` : "?limit=100";
      return (await (
        await raw(invite(token, `/comments${query}`))
      ).json()) as Schemas["PrismCommentsResponse"];
    },
    createInviteComment: async (
      token: string,
      body: Schemas["CreatePrismCommentRequest"],
      idempotencyKey?: string,
    ): Promise<Schemas["PrismCommentDto"]> => {
      const res = await raw(invite(token, "/comments"), {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          ...(idempotencyKey ? { "Idempotency-Key": idempotencyKey } : {}),
        },
        body: JSON.stringify(body),
      });
      return (await res.json()) as Schemas["PrismCommentDto"];
    },
    inviteMotionPosterUrl: (token: string) => url(invite(token, "/motion/poster")),
    inviteMotionStill: async (token: string, assetId: string) => {
      const res = await raw(invite(token, `/motion/stills/${encodeURIComponent(assetId)}`), {
        headers: { Accept: "image/png" },
      });
      return new Uint8Array(await res.arrayBuffer());
    },

    /** The MP4 through the authenticated API: access is checked again on every download. */
    downloadMotionExport: async (id: string, jobId: string) => {
      const res = await raw(
        `/v1/prisms/${encodeURIComponent(id)}/exports/${encodeURIComponent(jobId)}/download`,
        { headers: { Accept: "video/mp4" } },
      );
      return {
        blob: await res.blob(),
        filename: attachmentName(res.headers.get("Content-Disposition"), "motion.mp4"),
      };
    },
  };
}
