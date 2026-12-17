import type { components, paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";

type OpenApiClient = ReturnType<typeof createClient<paths>>;
type Schemas = components["schemas"];

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

/** Prism review threads. Motion roots and replies carry a client `Idempotency-Key` so a retry posts once. */
export function createPrismCommentMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
) {
  const one = (id: string, commentId: string) => ({
    params: { path: { id, comment_id: commentId } },
  });
  return {
    listPrismComments: (id: string) =>
      unwrap(client.GET("/v1/prisms/{id}/comments", { params: { path: { id } } })),
    createPrismComment: (
      id: string,
      body: Schemas["CreatePrismCommentRequest"],
      idempotencyKey?: string,
    ) =>
      unwrap(
        client.POST("/v1/prisms/{id}/comments", {
          params: { path: { id } },
          body,
          ...(idempotencyKey ? { headers: { "Idempotency-Key": idempotencyKey } } : {}),
        }),
      ),
    updatePrismComment: (
      id: string,
      commentId: string,
      body: Schemas["UpdatePrismCommentRequest"],
    ) =>
      unwrap(
        client.PATCH("/v1/prisms/{id}/comments/{comment_id}", { ...one(id, commentId), body }),
      ),
    deletePrismComment: (id: string, commentId: string) =>
      unwrapEmpty(client.DELETE("/v1/prisms/{id}/comments/{comment_id}", one(id, commentId))),
    /** Re-pins a root on one version; `expectedPlacementRevision` is 0 when it has none there yet. */
    putPrismCommentPlacement: (
      id: string,
      rootId: string,
      version: number,
      body: Schemas["PutPrismCommentPlacementRequest"],
      idempotencyKey: string,
    ) =>
      unwrap(
        client.PUT("/v1/prisms/{id}/comments/{rootId}/placements/{version}", {
          params: {
            path: { id, rootId, version },
            header: { "Idempotency-Key": idempotencyKey },
          },
          body,
        }),
      ),
  };
}
