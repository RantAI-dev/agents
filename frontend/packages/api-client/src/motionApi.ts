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
  };
}
