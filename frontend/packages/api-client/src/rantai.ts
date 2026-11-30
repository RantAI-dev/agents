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
export type MeProfileDto = Schemas["MeProfileDto"];
export type UpdateMeRequest = Schemas["UpdateMeRequest"];
export type UserSessionDto = Schemas["UserSessionDto"];
export type UserSessionsResponse = Schemas["UserSessionsResponse"];
export type UsageSummaryDto = Schemas["UsageSummaryDto"];
export type ModelUsageRow = Schemas["ModelUsageRow"];
export type DayUsageRow = Schemas["DayUsageRow"];
export type UpdateChatRequest = Schemas["UpdateChatRequest"];
export type KbDocumentDetailDto = Schemas["KbDocumentDetailDto"];
export type DesignSystemDto = Schemas["DesignSystemDto"];
export type DesignSystemsPage = Schemas["DesignSystemsPage"];
export type CreateDesignSystemRequest = Schemas["CreateDesignSystemRequest"];
export type AgentDraftPayload = Schemas["AgentDraftPayload"];
export type DraftAgentRequest = Schemas["DraftAgentRequest"];
export type DraftAgentResponse = Schemas["DraftAgentResponse"];
export type AgentGrantDto = Schemas["AgentGrantDto"];
export type AgentGrantsResponse = Schemas["AgentGrantsResponse"];
export type UpsertAgentGrantRequest = Schemas["UpsertAgentGrantRequest"];
export type InviteUserRequest = Schemas["InviteUserRequest"];
export type InvitedUserDto = Schemas["InvitedUserDto"];
export type AccessCheckRequest = Schemas["AccessCheckRequest"];
export type AccessCheckResponse = Schemas["AccessCheckResponse"];
export type IdentityProviderDto = Schemas["IdentityProviderDto"];
export type IdentityProvidersPage = Schemas["IdentityProvidersPage"];
export type CreateIdentityProviderRequest = Schemas["CreateIdentityProviderRequest"];
export type ProjectPage = Schemas["ProjectPage"];
export type ProjectDto = Schemas["ProjectDto"];
export type CreateProjectRequest = Schemas["CreateProjectRequest"];
export type UpdateProjectRequest = Schemas["UpdateProjectRequest"];
export type ChatPage = Schemas["ChatPage"];
export type ChatSessionDto = Schemas["ChatSessionDto"];
export type ChatDetailDto = Schemas["ChatDetailDto"];
export type ChatMessageDto = Schemas["ChatMessageDto"];
export type ChatCitationDto = Schemas["ChatCitationDto"];
export type ChatAttachmentDto = Schemas["ChatAttachmentDto"];
export type UploadFileRequest = Schemas["UploadFileRequest"];
export type CreateChatRequest = Schemas["CreateChatRequest"];
export type PostMessageRequest = Schemas["PostMessageRequest"];
export type MemoryPage = Schemas["MemoryPage"];
export type MemoryDto = Schemas["MemoryDto"];
export type MemorySection = Schemas["MemorySection"];
export type CreateMemoryRequest = Schemas["CreateMemoryRequest"];
export type PatchMemoryRequest = Schemas["PatchMemoryRequest"];
export type MemoryCommandRequest = Schemas["MemoryCommandRequest"];
export type MemoryCommandChangeDto = Schemas["MemoryCommandChangeDto"];
export type MemoryCommandResponse = Schemas["MemoryCommandResponse"];
export type PersonalizationDto = Schemas["PersonalizationDto"];
export type PatchPersonalizationRequest = Schemas["PatchPersonalizationRequest"];
export type AgentDto = Schemas["AgentDto"];
export type AgentsPage = Schemas["AgentsPage"];
export type CreateAgentRequest = Schemas["CreateAgentRequest"];
export type UpdateAgentRequest = Schemas["UpdateAgentRequest"];
export type AgentVersionDto = Schemas["AgentVersionDto"];
export type AgentVersionsResponse = Schemas["AgentVersionsResponse"];
export type AgentEvalCaseDto = Schemas["AgentEvalCaseDto"];
export type CreateEvalCaseRequest = Schemas["CreateEvalCaseRequest"];
export type EvalCaseOutcomeDto = Schemas["EvalCaseOutcomeDto"];
export type AgentEvalRunDto = Schemas["AgentEvalRunDto"];
export type AgentEvalsResponse = Schemas["AgentEvalsResponse"];
export type AgentAnalyticsDto = Schemas["AgentAnalyticsDto"];
export type AgentAnalyticsVersionDto = Schemas["AgentAnalyticsVersionDto"];
export type AgentAnalyticsToolDto = Schemas["AgentAnalyticsToolDto"];
export type TestAgentRequest = Schemas["TestAgentRequest"];
export type TestHistoryTurn = Schemas["TestHistoryTurn"];
export type AgentDraftOverride = Schemas["AgentDraftOverride"];
export type RiskTier = Schemas["RiskTier"];
export type * from "./prismTypes";
import type * as PrismTypes from "./prismTypes";
export type KbDto = Schemas["KbDto"];
export type KbPage = Schemas["KbPage"];
export type CreateKbRequest = Schemas["CreateKbRequest"];
export type KbCapabilitiesDto = Schemas["KbCapabilitiesDto"];
export type KbDocumentDto = Schemas["KbDocumentDto"];
export type KbDocumentsPage = Schemas["KbDocumentsPage"];
export type CreateKbDocumentRequest = Schemas["CreateKbDocumentRequest"];
export type UploadKbFileRequest = Schemas["UploadKbFileRequest"];
export type KbJobDto = Schemas["KbJobDto"];
export type KbRetryJobResponse = Schemas["KbRetryJobResponse"];
export type RemoteStructureResponse = Schemas["RemoteStructureResponse"];
export type RemoteSectionDto = Schemas["RemoteSectionDto"];
export type RemoteContentResponse = Schemas["RemoteContentResponse"];
export type RemoteTableDto = Schemas["RemoteTableDto"];
export type KbTablesResponse = Schemas["KbTablesResponse"];
export type KbTableQueryRequest = Schemas["KbTableQueryRequest"];
export type RemoteTableQueryResult = Schemas["RemoteTableQueryResult"];
export type RemoteConfidenceDto = Schemas["RemoteConfidenceDto"];
export type RemoteMultiVersionWarningDto = Schemas["RemoteMultiVersionWarningDto"];
export type KbSearchRequest = Schemas["KbSearchRequest"];
export type KbSearchResponse = Schemas["KbSearchResponse"];
export type McpServerDto = Schemas["McpServerDto"];
export type McpServersPage = Schemas["McpServersPage"];
export type McpToolDto = Schemas["McpToolDto"];
export type CreateMcpServerRequest = Schemas["CreateMcpServerRequest"];
export type UpdateMcpServerRequest = Schemas["UpdateMcpServerRequest"];
export type McpApprovalDto = Schemas["McpApprovalDto"];
export type McpApprovalsPage = Schemas["McpApprovalsPage"];
export type CreateApprovalRequest = Schemas["CreateApprovalRequest"];
export type ApprovalDto = Schemas["ApprovalDto"];
export type VerifyApprovalRequest = Schemas["VerifyApprovalRequest"];
export type VerifyApprovalResponse = Schemas["VerifyApprovalResponse"];
export type PipelineDto = Schemas["PipelineDto"];
export type PipelinesPage = Schemas["PipelinesPage"];
export type CreatePipelineRequest = Schemas["CreatePipelineRequest"];
export type PipelineRunDto = Schemas["PipelineRunDto"];
export type RunPipelineRequest = Schemas["RunPipelineRequest"];
export type ValidateDeckRequest = Schemas["ValidateDeckRequest"];
export type ValidateDeckResponse = Schemas["ValidateDeckResponse"];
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

  const rawText = async (path: string, init: RequestInit = {}): Promise<string> => {
    let res: Response;
    try {
      res = await send(new Request(joinUrl(config.baseUrl, path), init));
    } catch {
      throw networkError();
    }
    if (!res.ok) throw await errorFromResponse(res);
    return await res.text();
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
    getMe: () => unwrap(client.GET("/v1/me")),
    updateMe: (body: UpdateMeRequest) => unwrap(client.PATCH("/v1/me", { body })),
    listMySessions: () => unwrap(client.GET("/v1/me/sessions")),
    revokeMySession: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/me/sessions/{id}", { params: { path: { id } } })),
    getUsageSummary: () => unwrap(client.GET("/v1/usage/summary")),

    // Workspace
    listProjects: (cursor?: string) =>
      unwrap(client.GET("/v1/projects", { params: { query: pageQuery(cursor) } })),
    createProject: (body: CreateProjectRequest) => unwrap(client.POST("/v1/projects", { body })),
    updateProject: (id: string, body: UpdateProjectRequest) =>
      unwrap(client.PATCH("/v1/projects/{id}", { params: { path: { id } }, body })),
    deleteProject: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/projects/{id}", { params: { path: { id } } })),
    listChats: (cursor?: string, projectId?: string) =>
      unwrap(
        client.GET("/v1/chats", {
          params: { query: { ...pageQuery(cursor), ...(projectId ? { projectId } : {}) } },
        }),
      ),
    createChat: (body: CreateChatRequest) => unwrap(client.POST("/v1/chats", { body })),
    getChat: (id: string) => unwrap(client.GET("/v1/chats/{id}", { params: { path: { id } } })),
    updateChat: (id: string, body: UpdateChatRequest) =>
      unwrap(client.PATCH("/v1/chats/{id}", { params: { path: { id } }, body })),
    deleteChat: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/chats/{id}", { params: { path: { id } } })),
    uploadFile: (body: UploadFileRequest) => unwrap(client.POST("/v1/files", { body })),
    deleteFile: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/files/{id}", { params: { path: { id } } })),
    fileContentUrl: (idOrPath: string) =>
      joinUrl(
        config.baseUrl,
        idOrPath.startsWith("/") ? idOrPath : `/v1/files/${encodeURIComponent(idOrPath)}/content`,
      ),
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
    listMemories: (
      query?:
        | string
        | {
            projectId?: string;
            section?: MemorySection;
            includeAllProjects?: boolean;
            q?: string;
            limit?: number;
            cursor?: string;
          },
    ) => {
      const q = typeof query === "string" ? { projectId: query } : (query ?? {});
      return unwrap(client.GET("/v1/memories", { params: { query: q } }));
    },
    createMemory: (body: CreateMemoryRequest) => unwrap(client.POST("/v1/memories", { body })),
    updateMemory: (id: string, body: PatchMemoryRequest) =>
      unwrap(client.PATCH("/v1/memories/{id}", { params: { path: { id } }, body })),
    deleteMemory: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/memories/{id}", { params: { path: { id } } })),
    runMemoryCommand: (body: MemoryCommandRequest) =>
      unwrap(client.POST("/v1/memories/command", { body })),
    getPersonalization: () => unwrap(client.GET("/v1/me/personalization")),
    updatePersonalization: (body: PatchPersonalizationRequest) =>
      unwrap(client.PATCH("/v1/me/personalization", { body })),

    // Agents
    listAgents: (cursor?: string) =>
      unwrap(client.GET("/v1/agents", { params: { query: pageQuery(cursor) } })),
    createAgent: (body: CreateAgentRequest) => unwrap(client.POST("/v1/agents", { body })),
    getAgent: (id: string) => unwrap(client.GET("/v1/agents/{id}", { params: { path: { id } } })),
    updateAgent: (id: string, body: UpdateAgentRequest) =>
      unwrap(client.PATCH("/v1/agents/{id}", { params: { path: { id } }, body })),
    deleteAgent: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/agents/{id}", { params: { path: { id } } })),
    listAgentVersions: (id: string) =>
      unwrap(client.GET("/v1/agents/{id}/versions", { params: { path: { id } } })),
    rollbackAgentVersion: (id: string, versionId: string) =>
      unwrap(
        client.POST("/v1/agents/{id}/versions/{versionId}/rollback", {
          params: { path: { id, versionId } },
        }),
      ),
    listAgentEvals: (id: string) =>
      unwrap(client.GET("/v1/agents/{id}/evals", { params: { path: { id } } })),
    createAgentEvalCase: (id: string, body: CreateEvalCaseRequest) =>
      unwrap(client.POST("/v1/agents/{id}/evals/cases", { params: { path: { id } }, body })),
    deleteAgentEvalCase: (id: string, caseId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/agents/{id}/evals/cases/{caseId}", {
          params: { path: { id, caseId } },
        }),
      ),
    runAgentEvals: (id: string) =>
      unwrap(client.POST("/v1/agents/{id}/evals/run", { params: { path: { id } } })),
    getAgentAnalytics: (id: string) =>
      unwrap(client.GET("/v1/agents/{id}/analytics", { params: { path: { id } } })),
    testAgentStream: (
      agentId: string,
      body: TestAgentRequest,
      onEvent: (event: ChatStreamEvent) => void,
      signal?: AbortSignal,
    ) =>
      streamRun(
        new Request(joinUrl(config.baseUrl, `/v1/agents/${encodeURIComponent(agentId)}/test`), {
          method: "POST",
          headers: { "Content-Type": "application/json", Accept: "text/event-stream" },
          body: JSON.stringify(body),
          ...(signal ? { signal } : {}),
        }),
        onEvent,
      ),
    draftAgent: (body: DraftAgentRequest) => unwrap(client.POST("/v1/agents/draft", { body })),
    listAgentGrants: (id: string) =>
      unwrap(client.GET("/v1/agents/{id}/grants", { params: { path: { id } } })),
    upsertAgentGrant: (id: string, body: UpsertAgentGrantRequest) =>
      unwrap(client.POST("/v1/agents/{id}/grants", { params: { path: { id } }, body })),
    deleteAgentGrant: (id: string, principalId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/agents/{id}/grants/{principalId}", {
          params: { path: { id, principalId } },
        }),
      ),

    // Design Systems
    listDesignSystems: () => unwrap(client.GET("/v1/design-systems")),
    createDesignSystem: (body: CreateDesignSystemRequest) =>
      unwrap(client.POST("/v1/design-systems", { body })),
    deleteDesignSystem: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/design-systems/{id}", { params: { path: { id } } })),

    // Knowledge Base & RAG
    getKbCapabilities: () => unwrap(client.GET("/v1/kb/capabilities")),
    listKbs: (cursor?: string) =>
      unwrap(client.GET("/v1/kb", { params: { query: pageQuery(cursor) } })),
    createKb: (body: CreateKbRequest) => unwrap(client.POST("/v1/kb", { body })),
    deleteKb: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/kb/{id}", { params: { path: { id } } })),
    listKbDocuments: (id: string, cursor?: string) =>
      unwrap(
        client.GET("/v1/kb/{id}/documents", {
          params: { path: { id }, query: pageQuery(cursor) },
        }),
      ),
    getKbDocument: (id: string, docId: string) =>
      unwrap(client.GET("/v1/kb/{id}/documents/{docId}", { params: { path: { id, docId } } })),
    createKbDocument: (id: string, body: CreateKbDocumentRequest) =>
      unwrap(client.POST("/v1/kb/{id}/documents", { params: { path: { id } }, body })),
    uploadKbFile: (id: string, body: UploadKbFileRequest) =>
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
    queryKbTable: (id: string, tableId: string, body: KbTableQueryRequest) =>
      unwrap(
        client.POST("/v1/kb/{id}/tables/{tableId}/query", {
          params: { path: { id, tableId } },
          body,
        }),
      ),
    deleteKbDocument: (id: string, docId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/kb/{id}/documents/{docId}", { params: { path: { id, docId } } }),
      ),
    searchKb: (body: KbSearchRequest) => unwrap(client.POST("/v1/kb/search", { body })),

    // MCP Servers, Tools & Approvals
    listMcpServers: (cursor?: string) =>
      unwrap(client.GET("/v1/mcp/servers", { params: { query: pageQuery(cursor) } })),
    createMcpServer: (body: CreateMcpServerRequest) =>
      unwrap(client.POST("/v1/mcp/servers", { body })),
    updateMcpServer: (id: string, body: UpdateMcpServerRequest) =>
      unwrap(client.PATCH("/v1/mcp/servers/{id}", { params: { path: { id } }, body })),
    syncMcpServer: (id: string) =>
      unwrap(client.POST("/v1/mcp/servers/{id}/sync", { params: { path: { id } } })),
    deleteMcpServer: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/mcp/servers/{id}", { params: { path: { id } } })),
    listMcpApprovals: (cursor?: string) =>
      unwrap(client.GET("/v1/mcp/approvals", { params: { query: pageQuery(cursor) } })),
    createMcpApproval: (body: CreateApprovalRequest) =>
      unwrap(client.POST("/v1/mcp/approvals", { body })),
    verifyMcpApproval: (body: VerifyApprovalRequest) =>
      unwrap(client.POST("/v1/mcp/approvals/verify", { body })),

    // Pipelines & Sandbox
    listPipelines: (cursor?: string) =>
      unwrap(client.GET("/v1/pipelines", { params: { query: pageQuery(cursor) } })),
    createPipeline: (body: CreatePipelineRequest) => unwrap(client.POST("/v1/pipelines", { body })),
    deletePipeline: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/pipelines/{id}", { params: { path: { id } } })),
    runPipeline: (id: string, body: RunPipelineRequest) =>
      unwrap(client.POST("/v1/pipelines/{id}/run", { params: { path: { id } }, body })),
    validateDeck: (body: ValidateDeckRequest) =>
      unwrap(client.POST("/v1/sandbox/validate-deck", { body })),
    getSandboxStatus: () => unwrap(client.GET("/v1/sandbox/status")),
    pauseSandboxSession: (sessionId: string) =>
      unwrapEmpty(
        client.POST("/v1/sandbox/sessions/{session_id}/pause", {
          params: { path: { session_id: sessionId } },
        }),
      ),
    deleteSandboxSession: (sessionId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/sandbox/sessions/{session_id}", {
          params: { path: { session_id: sessionId } },
        }),
      ),

    // Prisms & billing
    listPrisms: (cursor?: string, q?: string) =>
      unwrap(
        client.GET("/v1/prisms", {
          params: { query: { ...pageQuery(cursor), ...(q?.trim() ? { q: q.trim() } : {}) } },
        }),
      ),
    createPrism: (body: PrismTypes.CreatePrismRequest) =>
      unwrap(client.POST("/v1/prisms", { body })),
    getPrism: (id: string) => unwrap(client.GET("/v1/prisms/{id}", { params: { path: { id } } })),
    duplicatePrism: (id: string, body: PrismTypes.DuplicatePrismRequest = {}) =>
      unwrap(client.POST("/v1/prisms/{id}/duplicate", { params: { path: { id } }, body })),
    getChatPrismRegistry: (chatId: string) =>
      unwrap(client.GET("/v1/chats/{id}/prisms", { params: { path: { id: chatId } } })),
    upsertChatPrismOccurrence: (
      chatId: string,
      body: PrismTypes.UpsertChatPrismOccurrenceRequest,
    ) =>
      unwrapEmpty(
        client.PUT("/v1/chats/{id}/prisms/occurrences", { params: { path: { id: chatId } }, body }),
      ),
    createPrismVersion: (id: string, body: PrismTypes.CreatePrismVersionRequest) =>
      unwrap(client.POST("/v1/prisms/{id}/versions", { params: { path: { id } }, body })),
    renderPrismHtml: (id: string, version: number, signal?: AbortSignal) =>
      rawText(
        `/v1/prisms/${encodeURIComponent(id)}/versions/${encodeURIComponent(String(version))}/render`,
        {
          headers: { Accept: "text/html" },
          ...(signal ? { signal } : {}),
        },
      ),
    runPrismCode: (id: string, body: PrismTypes.RunPrismCodeRequest) =>
      unwrap(client.POST("/v1/prisms/{id}/run", { params: { path: { id } }, body })),
    createPrismPreviewUrl: (id: string, body: PrismTypes.PreviewUrlRequest) =>
      unwrap(client.POST("/v1/prisms/{id}/preview-url", { params: { path: { id } }, body })),
    createPrismPublicLink: (id: string, body: PrismTypes.CreatePublicLinkRequest) =>
      unwrap(client.POST("/v1/prisms/{id}/public-links", { params: { path: { id } }, body })),
    listPrismGrants: (id: string) =>
      unwrap(client.GET("/v1/prisms/{id}/grants", { params: { path: { id } } })),
    upsertPrismGrant: (id: string, body: PrismTypes.UpsertPrismGrantRequest) =>
      unwrap(client.POST("/v1/prisms/{id}/grants", { params: { path: { id } }, body })),
    deletePrismGrant: (id: string, principalId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/prisms/{id}/grants/{principalId}", {
          params: { path: { id, principalId } },
        }),
      ),
    deletePrism: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/prisms/{id}", { params: { path: { id } } })),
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
    inviteAdminUser: (body: InviteUserRequest) =>
      unwrap(client.POST("/v1/admin/users/invite", { body })),
    offboardAdminUser: (userId: string) =>
      unwrap(client.POST("/v1/admin/users/{id}/offboard", { params: { path: { id: userId } } })),
    listAdminRoles: () => unwrap(client.GET("/v1/admin/roles")),
    createAdminRole: (body: CreateRoleRequest) => unwrap(client.POST("/v1/admin/roles", { body })),
    listAdminOrgUnits: () => unwrap(client.GET("/v1/admin/org-units")),
    createAdminOrgUnit: (body: CreateOrgUnitRequest) =>
      unwrap(client.POST("/v1/admin/org-units", { body })),
    runAdminAccessCheck: (body: AccessCheckRequest) =>
      unwrap(client.POST("/v1/admin/access-check", { body })),
    listAdminSso: () => unwrap(client.GET("/v1/admin/sso")),
    createAdminSso: (body: CreateIdentityProviderRequest) =>
      unwrap(client.POST("/v1/admin/sso", { body })),
    requestTenantErasure: (reason?: string) =>
      unwrap(client.POST("/v1/admin/erasure", { body: reason ? { reason } : {} })),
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
