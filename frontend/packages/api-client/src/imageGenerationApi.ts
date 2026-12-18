import type { components, paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";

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

/** Job states after which the server never changes the job again. */
export const IMAGE_JOB_TERMINAL = ["succeeded", "failed", "cancelled"] as const;

export function isImageJobTerminal(status: string): boolean {
  return (IMAGE_JOB_TERMINAL as readonly string[]).includes(status);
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
    getImageGeneration: (id: string) => unwrap(client.GET("/v1/image-generations/{id}", job(id))),
    cancelImageGeneration: (id: string) =>
      unwrap(client.POST("/v1/image-generations/{id}/cancel", job(id))),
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
