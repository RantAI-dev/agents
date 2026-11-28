// Typed v1 surface over `openapi-fetch`: every method resolves to the contract's response schema
// or throws `ApiRequestError`. Tokens travel only in headers/cookies, never in query strings.

import type { components, paths } from "@rantai/contracts";
import createClient from "openapi-fetch";
import { type ChatStreamEvent, type ChatStreamResult, decodeChatFrame } from "./chatStream";
import { ApiRequestError, errorFromEnvelope, errorFromResponse, networkError } from "./errors";
import type { ApiClientConfig } from "./index";
import { readSseStream } from "./sse";

type Schemas = components["schemas"];

export type LoginRequest = Schemas["LoginRequest"];
export type LoginResponse = Schemas["LoginResponse"];
export type SsoDiscoveryResponse = Schemas["SsoDiscoveryResponse"];
export type CapabilitiesResponse = Schemas["CapabilitiesResponse"];
export type ProjectPage = Schemas["ProjectPage"];
export type ProjectDto = Schemas["ProjectDto"];
export type CreateProjectRequest = Schemas["CreateProjectRequest"];
export type ChatPage = Schemas["ChatPage"];
export type ChatSessionDto = Schemas["ChatSessionDto"];
export type ChatDetailDto = Schemas["ChatDetailDto"];
export type ChatMessageDto = Schemas["ChatMessageDto"];
export type CreateChatRequest = Schemas["CreateChatRequest"];
export type PostMessageRequest = Schemas["PostMessageRequest"];
export type MemoryPage = Schemas["MemoryPage"];
export type MemoryDto = Schemas["MemoryDto"];
export type CreateMemoryRequest = Schemas["CreateMemoryRequest"];
export type PersonalizationDto = Schemas["PersonalizationDto"];
export type PatchPersonalizationRequest = Schemas["PatchPersonalizationRequest"];
export type PrismsPage = Schemas["PrismsPage"];
export type BillingPlansResponse = Schemas["BillingPlansResponse"];
export type BillingPlanDto = Schemas["BillingPlanDto"];
export type CreditsResponse = Schemas["CreditsResponse"];
export type CheckoutRequest = Schemas["CheckoutRequest"];
export type CheckoutResponse = Schemas["CheckoutResponse"];
export type Money = Schemas["Money"];
export type AdminUserList = Schemas["ListResponse_AdminUserRow"];
export type AdminUserRow = Schemas["AdminUserRow"];
export type RoleList = Schemas["ListResponse_RoleRow"];
export type RoleRow = Schemas["RoleRow"];
export type CreateRoleRequest = Schemas["CreateRoleRequest"];
export type OrgUnitList = Schemas["ListResponse_OrgUnitRow"];
export type OrgUnitRow = Schemas["OrgUnitRow"];
export type CreateOrgUnitRequest = Schemas["CreateOrgUnitRequest"];
export type AuditPage = Schemas["AuditPage"];
export type AuditEventRow = Schemas["AuditEventRow"];
export type OkResponse = Schemas["OkResponse"];

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

/** Turns an `openapi-fetch` result into data-or-throw; network failures become `network_error`. */
async function unwrap<T>(call: Promise<FetchResult<T>>): Promise<T> {
  let result: FetchResult<T>;
  try {
    result = await call;
  } catch (err) {
    if (err instanceof ApiRequestError) throw err;
    throw networkError();
  }
  if (!result.response.ok) throw errorFromEnvelope(result.response.status, result.error ?? null);
  return result.data as T;
}

async function unwrapEmpty(call: Promise<FetchResult<unknown>>): Promise<void> {
  await unwrap(call);
}

function pageQuery(cursor?: string): { cursor?: string } {
  return cursor ? { cursor } : {};
}

function joinUrl(baseUrl: string, path: string): string {
  return `${baseUrl.replace(/\/+$/, "")}${path}`;
}

export function createRantaiApi(config: ApiClientConfig) {
  /** Applies bearer + cookie transport to every request, typed or streaming. */
  const send = async (request: Request): Promise<Response> => {
    const headers = new Headers(request.headers);
    const token = config.getBearerToken ? await config.getBearerToken() : null;
    if (token) headers.set("Authorization", `Bearer ${token}`);
    // Bearer clients omit cookies outright so the two transports never mix. The mode is also
    // passed as init because some runtimes (Bun) ignore `credentials` on a constructed Request.
    const credentials = config.includeCredentials ? ("include" as const) : ("omit" as const);
    return config.fetch(new Request(request, { headers, credentials }), { credentials });
  };

  const client = createClient<paths>({ baseUrl: config.baseUrl, fetch: send });

  const rawJson = async <T>(path: string, init: RequestInit = {}): Promise<T> => {
    let res: Response;
    try {
      res = await send(new Request(joinUrl(config.baseUrl, path), init));
    } catch {
      throw networkError();
    }
    if (!res.ok) throw await errorFromResponse(res);
    return (await res.json()) as T;
  };

  const streamRun = async (
    request: Request,
    onEvent: (event: ChatStreamEvent) => void,
  ): Promise<ChatStreamResult> => {
    let res: Response;
    try {
      res = await send(request);
    } catch (err) {
      if (err instanceof Error && err.name === "AbortError") throw err;
      throw networkError();
    }
    if (!res.ok) throw await errorFromResponse(res);
    const result: ChatStreamResult = {
      runId: res.headers.get("x-run-id"),
      lastEventId: null,
      outcome: "incomplete",
    };
    if (!res.body) return result;
    await readSseStream(res.body, (frame) => {
      if (frame.id) result.lastEventId = frame.id;
      const event = decodeChatFrame(frame);
      if (!event) return;
      if (event.type === "done") result.outcome = "done";
      if (event.type === "failed") result.outcome = "failed";
      onEvent(event);
    });
    return result;
  };

  return {
    /** The underlying typed `openapi-fetch` client for endpoints without a helper yet. */
    raw: client,

    // Auth
    login: (body: LoginRequest) => unwrap(client.POST("/v1/auth/login", { body })),
    logout: () => unwrap(client.POST("/v1/auth/logout")),
    discoverSso: (email: string) =>
      unwrap(client.POST("/v1/auth/sso/discover", { body: { email } })),
    getCapabilities: () => unwrap(client.GET("/v1/me/capabilities")),

    // Workspace
    listProjects: (cursor?: string) =>
      unwrap(client.GET("/v1/projects", { params: { query: pageQuery(cursor) } })),
    createProject: (body: CreateProjectRequest) => unwrap(client.POST("/v1/projects", { body })),
    deleteProject: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/projects/{id}", { params: { path: { id } } })),
    listChats: (cursor?: string) =>
      unwrap(client.GET("/v1/chats", { params: { query: pageQuery(cursor) } })),
    createChat: (body: CreateChatRequest) => unwrap(client.POST("/v1/chats", { body })),
    getChat: (id: string) => unwrap(client.GET("/v1/chats/{id}", { params: { path: { id } } })),
    sendChatMessageStream: (
      chatId: string,
      body: PostMessageRequest,
      onEvent: (event: ChatStreamEvent) => void,
      signal?: AbortSignal,
    ) =>
      streamRun(
        new Request(joinUrl(config.baseUrl, `/v1/chats/${encodeURIComponent(chatId)}/messages`), {
          method: "POST",
          headers: { "Content-Type": "application/json", Accept: "text/event-stream" },
          body: JSON.stringify(body),
          ...(signal ? { signal } : {}),
        }),
        onEvent,
      ),
    /** Replays a run after `lastEventId` (or from the start when null) via `Last-Event-ID`. */
    resumeChatStream: (
      chatId: string,
      runId: string,
      lastEventId: string | null,
      onEvent: (event: ChatStreamEvent) => void,
      signal?: AbortSignal,
    ) => {
      const headers = new Headers({ Accept: "text/event-stream" });
      if (lastEventId) headers.set("Last-Event-ID", lastEventId);
      const path = `/v1/chats/${encodeURIComponent(chatId)}/runs/${encodeURIComponent(runId)}/stream`;
      return streamRun(
        new Request(joinUrl(config.baseUrl, path), { headers, ...(signal ? { signal } : {}) }),
        onEvent,
      );
    },
    listMemories: (projectId?: string) =>
      unwrap(client.GET("/v1/memories", { params: { query: projectId ? { projectId } : {} } })),
    createMemory: (body: CreateMemoryRequest) => unwrap(client.POST("/v1/memories", { body })),
    deleteMemory: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/memories/{id}", { params: { path: { id } } })),
    getPersonalization: () => unwrap(client.GET("/v1/me/personalization")),
    updatePersonalization: (body: PatchPersonalizationRequest) =>
      unwrap(client.PATCH("/v1/me/personalization", { body })),

    // Prisms & billing
    listPrisms: () => unwrap(client.GET("/v1/prisms")),
    listBillingPlans: () => unwrap(client.GET("/v1/billing/plans")),
    getBillingCredits: () => unwrap(client.GET("/v1/billing/credits")),
    createCheckout: (body: CheckoutRequest, idempotencyKey: string) =>
      unwrap(
        client.POST("/v1/billing/checkout", {
          body,
          headers: { "Idempotency-Key": idempotencyKey },
        }),
      ),

    // Admin
    listAdminUsers: () => unwrap(client.GET("/v1/admin/users")),
    offboardAdminUser: (userId: string) =>
      unwrap(client.POST("/v1/admin/users/{id}/offboard", { params: { path: { id: userId } } })),
    listAdminRoles: () => unwrap(client.GET("/v1/admin/roles")),
    createAdminRole: (body: CreateRoleRequest) => unwrap(client.POST("/v1/admin/roles", { body })),
    listAdminOrgUnits: () => unwrap(client.GET("/v1/admin/org-units")),
    createAdminOrgUnit: (body: CreateOrgUnitRequest) =>
      unwrap(client.POST("/v1/admin/org-units", { body })),
    // The server honours `?limit=` but the published contract omits it, so this one is raw.
    listAdminAuditEvents: (limit?: number) =>
      rawJson<AuditPage>(
        limit && Number.isInteger(limit) && limit > 0
          ? `/v1/admin/audit-events?limit=${limit}`
          : "/v1/admin/audit-events",
      ),
  };
}

export type RantaiApi = ReturnType<typeof createRantaiApi>;
