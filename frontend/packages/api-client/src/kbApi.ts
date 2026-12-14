import type { paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";
import type * as KbTypes from "./kbTypes";

type OpenApiClient = ReturnType<typeof createClient<paths>>;

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

/** The platform's own Blob: this package is shared with clients that have no DOM types. */
export type FileBlob = Awaited<ReturnType<Response["blob"]>>;

export function createKbMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
  pageQuery: (cursor?: string) => { cursor?: string },
  rawBlob: (path: string) => Promise<FileBlob>,
) {
  return {
    getKbCapabilities: () => unwrap(client.GET("/v1/kb/capabilities")),
    listKbs: (cursor?: string) =>
      unwrap(client.GET("/v1/kb", { params: { query: pageQuery(cursor) } })),
    createKb: (body: KbTypes.CreateKbRequest) => unwrap(client.POST("/v1/kb", { body })),
    updateKb: (id: string, body: KbTypes.UpdateKbRequest) =>
      unwrap(client.PATCH("/v1/kb/{id}", { params: { path: { id } }, body })),
    deleteKb: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/kb/{id}", { params: { path: { id } } })),
    listKbShareDirectory: (id: string) =>
      unwrap(client.GET("/v1/kb/{id}/share-directory", { params: { path: { id } } })),
    listKbGrants: (id: string) =>
      unwrap(client.GET("/v1/kb/{id}/grants", { params: { path: { id } } })),
    upsertKbGrant: (id: string, body: KbTypes.UpsertKbGrantRequest) =>
      unwrap(client.POST("/v1/kb/{id}/grants", { params: { path: { id } }, body })),
    deleteKbGrant: (id: string, principalId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/kb/{id}/grants/{principal_id}", {
          params: { path: { id, principal_id: principalId } },
        }),
      ),
    listKbDocuments: (id: string, cursor?: string) =>
      unwrap(
        client.GET("/v1/kb/{id}/documents", {
          params: { path: { id }, query: pageQuery(cursor) },
        }),
      ),
    getKbDocument: (id: string, docId: string) =>
      unwrap(client.GET("/v1/kb/{id}/documents/{docId}", { params: { path: { id, docId } } })),
    createKbDocument: (id: string, body: KbTypes.CreateKbDocumentRequest) =>
      unwrap(client.POST("/v1/kb/{id}/documents", { params: { path: { id } }, body })),
    uploadKbFile: (id: string, body: KbTypes.UploadKbFileRequest) =>
      unwrap(client.POST("/v1/kb/{id}/upload", { params: { path: { id } }, body })),
    getKbJob: (id: string, jobId: string) =>
      unwrap(client.GET("/v1/kb/{id}/jobs/{jobId}", { params: { path: { id, jobId } } })),
    retryKbJob: (id: string, jobId: string) =>
      unwrap(client.POST("/v1/kb/{id}/jobs/{jobId}/retry", { params: { path: { id, jobId } } })),
    getKbDocumentStructure: (id: string, docId: string) =>
      unwrap(
        client.GET("/v1/kb/{id}/documents/{docId}/structure", {
          params: { path: { id, docId } },
        }),
      ),
    getKbDocumentContent: (
      id: string,
      docId: string,
      query?: {
        section?: string;
        pageStart?: number;
        pageEnd?: number;
        chunkStart?: number;
        chunkEnd?: number;
        cursor?: string;
        maxChars?: number;
      },
    ) =>
      unwrap(
        client.GET("/v1/kb/{id}/documents/{docId}/content", {
          params: { path: { id, docId }, query: query ?? {} },
        }),
      ),
    listKbDocumentTables: (id: string, docId: string) =>
      unwrap(
        client.GET("/v1/kb/{id}/documents/{docId}/tables", {
          params: { path: { id, docId } },
        }),
      ),
    queryKbTable: (id: string, tableId: string, body: KbTypes.KbTableQueryRequest) =>
      unwrap(
        client.POST("/v1/kb/{id}/tables/{tableId}/query", {
          params: { path: { id, tableId } },
          body,
        }),
      ),
    /** The original bytes, typed as the server labels them; 404 when only the text was kept. */
    getKbDocumentFile: (id: string, docId: string): Promise<FileBlob> =>
      rawBlob(`/v1/kb/${encodeURIComponent(id)}/documents/${encodeURIComponent(docId)}/file`),
    deleteKbDocument: (id: string, docId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/kb/{id}/documents/{docId}", { params: { path: { id, docId } } }),
      ),
    searchKb: (body: KbTypes.KbSearchRequest) => unwrap(client.POST("/v1/kb/search", { body })),

    // Wave 2 & 3 — verifiable evidence, versions, diagnostics, reconcile, reindex, connectors
    getEvidence: (id: string) =>
      unwrap(client.GET("/v1/evidence/{id}", { params: { path: { id } } })),
    listKbDocumentVersions: (id: string, docId: string) =>
      unwrap(
        client.GET("/v1/kb/{id}/documents/{docId}/versions", {
          params: { path: { id, docId } },
        }),
      ),
    reindexKbDocument: (id: string, docId: string) =>
      unwrap(
        client.POST("/v1/kb/{id}/documents/{docId}/reindex", {
          params: { path: { id, docId } },
        }),
      ),
    getKbDiagnostics: (id: string) =>
      unwrap(client.GET("/v1/kb/{id}/diagnostics", { params: { path: { id } } })),
    reconcileKb: (id: string) =>
      unwrap(client.POST("/v1/kb/{id}/reconcile", { params: { path: { id } } })),
    listKbConnectors: (id: string) =>
      unwrap(client.GET("/v1/kb/{id}/connectors", { params: { path: { id } } })),
    createKbConnector: (id: string, body: KbTypes.CreateKbConnectorRequest) =>
      unwrap(client.POST("/v1/kb/{id}/connectors", { params: { path: { id } }, body })),
    deleteKbConnector: (id: string, connectorId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/kb/{id}/connectors/{connectorId}", {
          params: { path: { id, connectorId } },
        }),
      ),
    triggerKbSync: (id: string, connectorId: string, body: KbTypes.TriggerKbSyncRequest = {}) =>
      unwrap(
        client.POST("/v1/kb/{id}/connectors/{connectorId}/sync", {
          params: { path: { id, connectorId } },
          body,
        }),
      ),
    listKbSyncRuns: (id: string, connectorId: string) =>
      unwrap(
        client.GET("/v1/kb/{id}/connectors/{connectorId}/runs", {
          params: { path: { id, connectorId } },
        }),
      ),
  };
}
