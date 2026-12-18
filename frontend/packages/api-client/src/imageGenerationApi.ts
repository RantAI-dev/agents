import type { components, paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";
import { ApiRequestError } from "./errors";

type OpenApiClient = ReturnType<typeof createClient<paths>>;
type Schemas = components["schemas"];

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

export type ImageModelDto = Schemas["ImageModelDto"];
export type ImageCapabilitiesDto = Schemas["ImageCapabilitiesDto"];
export type ImageGenerationDto = Schemas["ImageGenerationDto"];
export type ImageSettingsDto = Schemas["ImageSettingsDto"];
export type CreateImageGenerationRequest = Schemas["CreateImageGenerationRequest"];
export type AdminImageModelDto = Schemas["AdminImageModelDto"];
export type AdminUpdateImageModelRequest = Schemas["AdminUpdateImageModelRequest"];
export type ImagePreferencesDto = Schemas["PreferencesResponse"];
export type ImageProposalDto = Schemas["ImageProposalDto"];
export type RequoteImageGenerationRequest = Schemas["RequoteImageGenerationRequest"];
export type ImageQuoteDto = Schemas["RequoteImageGenerationResponse"];
export type AdminImageCatalogEntryDto = Schemas["AdminImageCatalogEntryDto"];
export type AdminImageCatalogResponse = Schemas["AdminImageCatalogResponse"];
export type AdminImageSettingsDto = Schemas["AdminImageGenerationSettingsDto"];
/** An omitted field keeps the stored value; an explicit `null` clears it. */
export type AdminImageSettingsUpdate = Schemas["AdminImageGenerationSettingsUpdateRequest"];
export type ImageDeclineReason = Schemas["DeclineReason"];

/** Display phases of a job; `generating` and `finalizing` are both `running`. */
export type ImageJobPhase = "queued" | "generating" | "finalizing" | "done";

/** Why an approval was refused with `409`: the quote moved on and needs a fresh confirmation. */
export type StaleQuoteReason = "quote_superseded" | "quote_expired";

/** Job states after which the server never changes the job again. */
export const IMAGE_JOB_TERMINAL = ["succeeded", "failed", "cancelled"] as const;

export function isImageJobTerminal(status: string): boolean {
  return (IMAGE_JOB_TERMINAL as readonly string[]).includes(status);
}

/** The reason a `409` gave for refusing a quote that is no longer current; `null` for anything else. */
/** Why a proposal refused a decline or an approval with `409`: it already went the other way. */
export function proposalSettledReason(
  err: unknown,
): "proposal_declined" | "proposal_approved" | null {
  if (!(err instanceof ApiRequestError) || err.status !== 409) return null;
  const reason = err.details.reason;
  return reason === "proposal_declined" || reason === "proposal_approved" ? reason : null;
}

export function staleQuoteReason(err: unknown): StaleQuoteReason | null {
  if (!(err instanceof ApiRequestError) || err.status !== 409) return null;
  const reason = err.details.reason;
  return reason === "quote_superseded" || reason === "quote_expired" ? reason : null;
}

/**
 * Catalog keys are `provider/model` and may hold more slashes. The route is a wildcard, so each
 * segment is encoded on its own and the slashes stay real path separators.
 */
export function imageModelPath(key: string): string {
  return `/v1/admin/image-models/${key.split("/").map(encodeURIComponent).join("/")}`;
}

export function createImageGenerationMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  rawJson: <T>(path: string, init?: RequestInit) => Promise<T>,
  absoluteUrl: (path: string) => string,
) {
  const job = (id: string) => ({ params: { path: { id } } });
  return {
    /** Enabled models only; a disabled model never reaches a user or a tool. */
    listImageModels: () => unwrap(client.GET("/v1/image-models")),
    /** Approves one proposal. Reuse `idempotencyKey` for every retry of the same approval. */
    createImageGeneration: (
      chatId: string,
      body: CreateImageGenerationRequest,
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/chats/{id}/image-generations", {
          params: { path: { id: chatId } },
          body,
          headers: { "Idempotency-Key": idempotencyKey },
        }),
      ),
    /**
     * Prices an edited proposal and supersedes its previous quote. Send a fresh `idempotencyKey`
     * for every distinct edit; reuse it only to retry the same request.
     */
    requoteImageGeneration: (
      proposalId: string,
      body: RequoteImageGenerationRequest,
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/image-generation-proposals/{id}/quotes", {
          params: { path: { id: proposalId } },
          body,
          headers: { "Idempotency-Key": idempotencyKey },
        }),
      ),
    /** Declines a proposal so it is never generated. Reuse `idempotencyKey` for every retry. */
    declineImageGeneration: (
      proposalId: string,
      reason: ImageDeclineReason,
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/image-generation-proposals/{id}/decline", {
          params: { path: { id: proposalId } },
          body: { reason },
          headers: { "Idempotency-Key": idempotencyKey },
        }),
      ),
    getImageGeneration: (id: string) => unwrap(client.GET("/v1/image-generations/{id}", job(id))),
    cancelImageGeneration: (id: string) =>
      unwrap(client.POST("/v1/image-generations/{id}/cancel", job(id))),
    /** The job's owner-only output route (`assetThumbnailUrl`) as a URL an `<img>` can load. */
    imageGenerationOutputUrl: (path: string) => absoluteUrl(path),
    /** Every catalog entry, disabled ones included. */
    listAdminImageModels: () => unwrap(client.GET("/v1/admin/image-models")),
    /** Workspace caps, fallback order and default settings. */
    getAdminImageSettings: () => unwrap(client.GET("/v1/admin/image-generation/settings")),
    updateAdminImageSettings: (body: AdminImageSettingsUpdate) =>
      unwrap(client.PUT("/v1/admin/image-generation/settings", { body })),
    /** Only the model's own flags; workspace settings have their own route. */
    updateAdminImageModel: (key: string, body: AdminUpdateImageModelRequest) =>
      rawJson<AdminImageModelDto>(imageModelPath(key), {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      }),
    getImagePreferences: () => unwrap(client.GET("/v1/me/preferences")),
    /** `null` clears the personal default so the workspace default applies. */
    setDefaultImageModel: (key: string | null) =>
      unwrap(client.PUT("/v1/me/preferences", { body: { defaultImageModel: key } })),
  };
}
