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

export type AssetDto = Schemas["AssetDto"];
export type AssetPage = Schemas["AssetPage"];
export type AssetUsageDto = Schemas["AssetUsageDto"];
export type AssetUsagePrismDto = Schemas["AssetUsagePrismDto"];
export type AssetCatalogEntry = Schemas["AssetCatalogEntry"];
export type AssetCatalogPage = Schemas["AssetCatalogPage"];
export type PrismVersionAssetDto = Schemas["PrismVersionAssetDto"];
export type PrismVersionAssetPage = Schemas["PrismVersionAssetPage"];
export type UpdateAssetRequest = Schemas["UpdateAssetRequest"];
export type AssetSelection = Schemas["AssetSelection"];

/** How a turn may use a picked asset: put its pixels in the artifact, or only look at it. */
export type AssetUse = "place" | "reference_only";

export interface AssetListQuery {
  q?: string;
  role?: string;
  cursor?: string;
  limit?: number;
}

/** One project that would gain or lose the asset, as the server summarised its audience. */
export interface ApprovalAudienceProject {
  projectId: string;
  grantCount: number;
}

export interface ApprovalArtifact {
  prismId: string;
  title: string;
  versions: number[];
  latestVersion: number;
}

/**
 * What a `409 approval_required` from an asset route asks the person to confirm. The token is
 * bound to exactly these facts and expires; a changed fact or an old token earns a fresh one.
 */
export interface AssetApproval {
  action: string;
  confirmToken: string;
  expiresAt: string;
  /** Members and groups with a grant on the destination project (promotion). */
  projectGrants: number | null;
  /** Live chat and project bindings that lose the asset (revocation). */
  chatBindings: number | null;
  projectBindings: number | null;
  versionPins: number | null;
  projects: ApprovalAudienceProject[];
  artifactCount: number;
  artifacts: ApprovalArtifact[];
}

function record(value: unknown): Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

function count(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function artifactOf(value: unknown): ApprovalArtifact | null {
  const r = record(value);
  if (typeof r.prismId !== "string") return null;
  return {
    prismId: r.prismId,
    title: typeof r.title === "string" ? r.title : "",
    versions: Array.isArray(r.versions) ? r.versions.filter((v) => typeof v === "number") : [],
    latestVersion: count(r.latestVersion) ?? 0,
  };
}

/** The confirmation a `409 approval_required` carries; `null` for any other error. */
export function assetApprovalOf(err: unknown): AssetApproval | null {
  if (!(err instanceof ApiRequestError) || err.status !== 409) return null;
  if (err.code !== "approval_required" && err.serverCode !== "approval_required") return null;
  const d = err.details;
  if (typeof d.confirmToken !== "string" || typeof d.expiresAt !== "string") return null;
  const impact = record(d.impact);
  const audience = record(d.audience);
  const affected = record(d.affectedArtifacts);
  const rawProjects =
    audience.kind === "project"
      ? [audience]
      : Array.isArray(audience.projects)
        ? audience.projects
        : [];
  const projects = rawProjects.flatMap((p) => {
    const r = record(p);
    return typeof r.projectId === "string"
      ? [{ projectId: r.projectId, grantCount: count(r.grantCount) ?? 0 }]
      : [];
  });
  const artifacts = (Array.isArray(affected.prisms) ? affected.prisms : []).flatMap((p) => {
    const a = artifactOf(p);
    return a ? [a] : [];
  });
  return {
    action: typeof d.action === "string" ? d.action : "",
    confirmToken: d.confirmToken,
    expiresAt: d.expiresAt,
    projectGrants: count(impact.projectGrants),
    chatBindings: count(impact.chatBindings),
    projectBindings: count(impact.projectBindings),
    versionPins: count(impact.versionPins),
    projects,
    artifactCount: count(affected.count) ?? artifacts.length,
    artifacts,
  };
}

function listQuery(query: AssetListQuery = {}): AssetListQuery {
  const out: AssetListQuery = {};
  const q = query.q?.trim();
  if (q) out.q = q;
  if (query.role) out.role = query.role;
  if (query.cursor) out.cursor = query.cursor;
  if (query.limit !== undefined) out.limit = query.limit;
  return out;
}

export function createAssetMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
  absoluteUrl: (path: string) => string,
) {
  const one = (id: string) => ({ params: { path: { id } } });
  return {
    /** The caller's images in one saved chat, newest first. */
    listChatAssets: (chatId: string, query?: AssetListQuery) =>
      unwrap(
        client.GET("/v1/chats/{id}/assets", {
          params: { path: { id: chatId }, query: listQuery(query) },
        }),
      ),
    /** A project's shared images; needs view access to the project. */
    listProjectAssets: (projectId: string, query?: AssetListQuery) =>
      unwrap(
        client.GET("/v1/projects/{id}/assets", {
          params: { path: { id: projectId }, query: listQuery(query) },
        }),
      ),
    listAssetCatalog: (query?: AssetListQuery) =>
      unwrap(client.GET("/v1/asset-catalog", { params: { query: listQuery(query) } })),
    getAsset: (id: string) => unwrap(client.GET("/v1/assets/{id}", one(id))),
    updateAsset: (id: string, body: UpdateAssetRequest) =>
      unwrap(client.PATCH("/v1/assets/{id}", { ...one(id), body })),
    /** Impact counts; only the uploader or an admin may read them (`403` otherwise). */
    getAssetUsage: (id: string) => unwrap(client.GET("/v1/assets/{id}/usage", one(id))),
    /** The server's `thumbnailUrl` as a URL an `<img>` can load; it re-checks access per read. */
    assetThumbnailUrl: (pathOrId: string) =>
      absoluteUrl(
        pathOrId.startsWith("/")
          ? pathOrId
          : `/v1/assets/${encodeURIComponent(pathOrId)}/thumbnail`,
      ),
    listPrismVersionAssets: (prismId: string, version: number) =>
      unwrap(
        client.GET("/v1/prisms/{id}/versions/{version}/assets", {
          params: { path: { id: prismId, version } },
        }),
      ),
    /**
     * Copies an asset into a project. Without a valid `confirmToken` the server answers
     * `409 approval_required` with the project's audience; read it with `assetApprovalOf`.
     * Reuse `idempotencyKey` only to retry the same request.
     */
    promoteAssetToProject: (
      projectId: string,
      body: { assetId: string; confirmToken?: string | null },
      idempotencyKey: string,
    ) =>
      unwrap(
        client.POST("/v1/projects/{id}/assets", {
          params: { path: { id: projectId }, header: { "Idempotency-Key": idempotencyKey } },
          body,
        }),
      ),
    /**
     * Removes a project asset and revokes what was derived from it. Without a valid
     * `confirmToken` the server answers `409 approval_required` with the impact; send the token
     * in the `DELETE` JSON body like the other confirmation routes.
     */
    removeProjectAsset: (projectId: string, assetId: string, confirmToken?: string | null) =>
      unwrapEmpty(
        client.DELETE("/v1/projects/{id}/assets/{assetId}", {
          params: { path: { id: projectId, assetId } },
          body: confirmToken ? { confirmToken } : {},
        }),
      ),
    /** Blocks delivery everywhere. The first call returns the impact as `409 approval_required`. */
    revokeAsset: (id: string, confirmToken?: string | null) =>
      unwrapEmpty(
        client.POST("/v1/assets/{id}/revoke", {
          ...one(id),
          body: confirmToken ? { confirmToken } : {},
        }),
      ),
  };
}
