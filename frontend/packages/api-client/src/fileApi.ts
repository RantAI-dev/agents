import type { components, paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";

type OpenApiClient = ReturnType<typeof createClient<paths>>;

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

type UploadFileRequest = components["schemas"]["UploadFileRequest"];

/** The caller's uploads: chat attachments, and the audio beds an MP4 export may use. */
export function createFileMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
) {
  return {
    /** Unexpired uploads, newest first; `kind` narrows to one kind such as `audio`. */
    listFiles: (query: { kind?: string; limit?: number; cursor?: string | null } = {}) =>
      unwrap(
        client.GET("/v1/files", {
          params: {
            query: {
              ...(query.kind ? { kind: query.kind } : {}),
              ...(query.limit === undefined ? {} : { limit: query.limit }),
              ...(query.cursor ? { cursor: query.cursor } : {}),
            },
          },
        }),
      ),
    uploadFile: (body: UploadFileRequest) => unwrap(client.POST("/v1/files", { body })),
    deleteFile: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/files/{id}", { params: { path: { id } } })),
  };
}
