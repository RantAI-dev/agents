// Typed v1 surface over `openapi-fetch`: every method resolves to the contract's response schema
// or throws `ApiRequestError`. Tokens travel only in headers/cookies, never in query strings.

import type { components, paths } from "@rantai/contracts";
import createClient from "openapi-fetch";
import { type ChatStreamEvent, type ChatStreamResult, decodeChatFrame } from "./chatStream";
import { ApiRequestError, errorFromEnvelope, errorFromResponse, networkError } from "./errors";
import type { ApiClientConfig } from "./index";
import { createProjectMethods } from "./projectApi";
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
export type DesignSystemDto = Schemas["DesignSystemDto"];
export type DesignSystemsPage = Schemas["DesignSystemsPage"];
export type CreateDesignSystemRequest = Schemas["CreateDesignSystemRequest"];
export type AgentDraftPayload = Schemas["AgentDraftPayload"];
export type DraftAgentRequest = Schemas["DraftAgentRequest"];
export type DraftAgentResponse = Schemas["DraftAgentResponse"];
export type AgentGrantDto = Schemas["AgentGrantDto"];
export type AgentGrantsResponse = Schemas["AgentGrantsResponse"];
export type UpsertAgentGrantRequest = Schemas["UpsertAgentGrantRequest"];
export type * from "./projectTypes";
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
export type UpdateEvalCaseRequest = Schemas["UpdateEvalCaseRequest"];
export type RunAgentEvalsRequest = Schemas["RunAgentEvalsRequest"];
export type EvalHistoryTurnDto = Schemas["EvalHistoryTurnDto"];
export type EvalCaseOutcomeDto = Schemas["EvalCaseOutcomeDto"];
export type EvalTrialOutcomeDto = Schemas["EvalTrialOutcomeDto"];
export type EvalCriterionOutcomeDto = Schemas["EvalCriterionOutcomeDto"];
export type EvalToolStatusDto = Schemas["EvalToolStatusDto"];
export type AgentEvalRunDto = Schemas["AgentEvalRunDto"];
export type PublishCheckDto = Schemas["PublishCheckDto"];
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
export type * from "./accountTypes";
import { createAccountMethods } from "./accountApi";
export type * from "./kbTypes";
import { createKbMethods } from "./kbApi";
export type * from "./mcpTypes";
import { createMcpMethods } from "./mcpApi";
export type PipelineDto = Schemas["PipelineDto"];
export type PipelinesPage = Schemas["PipelinesPage"];
export type CreatePipelineRequest = Schemas["CreatePipelineRequest"];
export type UpdatePipelineRequest = Schemas["UpdatePipelineRequest"];
export type PipelineRunDto = Schemas["PipelineRunDto"];
export type PipelineRunsPage = Schemas["PipelineRunsPage"];
export type RunPipelineRequest = Schemas["RunPipelineRequest"];
export type ResumePipelineRunRequest = Schemas["ResumePipelineRunRequest"];
export type ValidateDeckRequest = Schemas["ValidateDeckRequest"];
export type ValidateDeckResponse = Schemas["ValidateDeckResponse"];
export type * from "./adminTypes";
import type * as AdminTypes from "./adminTypes";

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
    getAuthProviders: () => unwrap(client.GET("/v1/auth/providers")),
    login: (body: LoginRequest) => unwrap(client.POST("/v1/auth/login", { body })),
    logout: () => unwrap(client.POST("/v1/auth/logout")),
    discoverSso: (email: string) =>
      unwrap(client.POST("/v1/auth/sso/discover", { body: { email } })),
    getCapabilities: () => unwrap(client.GET("/v1/me/capabilities")),
    getMe: () => unwrap(client.GET("/v1/me")),
    updateMe: (body: UpdateMeRequest) => unwrap(client.PATCH("/v1/me", { body })),
    listMySessions: () => unwrap(client.GET("/v1/me/sessions")),
    revokeOtherMySessions: () => unwrap(client.DELETE("/v1/me/sessions")),
    revokeMySession: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/me/sessions/{id}", { params: { path: { id } } })),
    ...createAccountMethods(client, unwrap, unwrapEmpty, rawText, (p) =>
      joinUrl(config.baseUrl, p),
    ),

    // Workspace
    ...createProjectMethods(client, unwrap, unwrapEmpty, pageQuery, (p) =>
      joinUrl(config.baseUrl, p),
    ),
    listChats: (cursor?: string, projectId?: string, q?: string) =>
      unwrap(
        client.GET("/v1/chats", {
          params: {
            query: {
              ...pageQuery(cursor),
              ...(projectId ? { projectId } : {}),
              ...(q?.trim() ? { q: q.trim() } : {}),
            },
          },
        }),
      ),
    createChat: (body: CreateChatRequest) => unwrap(client.POST("/v1/chats", { body })),
    getChat: (id: string) => unwrap(client.GET("/v1/chats/{id}", { params: { path: { id } } })),
    updateChat: (id: string, body: UpdateChatRequest) =>
      unwrap(client.PATCH("/v1/chats/{id}", { params: { path: { id } }, body })),
    pinChatAgent: (id: string, agentId: string, correctsLatest?: boolean) =>
      unwrap(
        client.POST("/v1/chats/{id}/pin-agent", {
          params: { path: { id } },
          body: { agentId, ...(correctsLatest === undefined ? {} : { correctsLatest }) },
        }),
      ),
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
    updateAgentEvalCase: (id: string, caseId: string, body: UpdateEvalCaseRequest) =>
      unwrap(
        client.PATCH("/v1/agents/{id}/evals/cases/{caseId}", {
          params: { path: { id, caseId } },
          body,
        }),
      ),
    deleteAgentEvalCase: (id: string, caseId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/agents/{id}/evals/cases/{caseId}", {
          params: { path: { id, caseId } },
        }),
      ),
    runAgentEvals: (id: string, body?: { trials?: 1 | 3 | 5 }) =>
      unwrap(
        client.POST("/v1/agents/{id}/evals/run", {
          params: { path: { id } },
          body: body ?? {},
        }),
      ),
    cancelAgentEvalRun: (id: string, runId: string) =>
      unwrap(
        client.POST("/v1/agents/{id}/evals/runs/{runId}/cancel", {
          params: { path: { id, runId } },
        }),
      ),
    tryRouting: (body: AdminTypes.TryRoutingRequest) =>
      unwrap(client.POST("/v1/admin/routing/try", { body })),
    listRoutingTests: (cursor?: string) =>
      unwrap(client.GET("/v1/admin/routing/tests", { params: { query: pageQuery(cursor) } })),
    createRoutingTests: (body: AdminTypes.CreateRoutingTestsRequest) =>
      unwrap(client.POST("/v1/admin/routing/tests", { body })),
    updateRoutingTest: (id: string, body: AdminTypes.UpdateRoutingTestRequest) =>
      unwrap(client.PATCH("/v1/admin/routing/tests/{id}", { params: { path: { id } }, body })),
    deleteRoutingTest: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/admin/routing/tests/{id}", { params: { path: { id } } })),
    startRoutingRun: (body?: AdminTypes.StartRoutingRunRequest) =>
      unwrap(client.POST("/v1/admin/routing/runs", { body: body ?? {} })),
    listRoutingRuns: () => unwrap(client.GET("/v1/admin/routing/runs")),
    getRoutingRun: (id: string) =>
      unwrap(client.GET("/v1/admin/routing/runs/{id}", { params: { path: { id } } })),
    cancelRoutingRun: (id: string) =>
      unwrap(client.POST("/v1/admin/routing/runs/{id}/cancel", { params: { path: { id } } })),
    listRoutingExamples: () => unwrap(client.GET("/v1/admin/routing/examples")),
    createRoutingExample: (body: AdminTypes.CreateRoutingExampleRequest) =>
      unwrap(client.POST("/v1/admin/routing/examples", { body })),
    deleteRoutingExample: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/admin/routing/examples/{id}", { params: { path: { id } } })),
    startRoutingPreview: (body: AdminTypes.StartRoutingPreviewRequest) =>
      unwrap(client.POST("/v1/admin/routing/previews", { body })),
    getRoutingPreview: (id: string) =>
      unwrap(client.GET("/v1/admin/routing/previews/{id}", { params: { path: { id } } })),
    cancelRoutingPreview: (id: string) =>
      unwrap(client.POST("/v1/admin/routing/previews/{id}/cancel", { params: { path: { id } } })),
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
    ...createKbMethods(client, unwrap, unwrapEmpty, pageQuery),

    // MCP Servers, Tools, Credentials, Grants, Approvals & Governance
    ...createMcpMethods(client, unwrap, unwrapEmpty, pageQuery),

    // Pipelines & Sandbox
    listPipelines: (cursor?: string) =>
      unwrap(client.GET("/v1/pipelines", { params: { query: pageQuery(cursor) } })),
    createPipeline: (body: CreatePipelineRequest) => unwrap(client.POST("/v1/pipelines", { body })),
    updatePipeline: (id: string, body: UpdatePipelineRequest) =>
      unwrap(client.PATCH("/v1/pipelines/{id}", { params: { path: { id } }, body })),
    deletePipeline: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/pipelines/{id}", { params: { path: { id } } })),
    runPipeline: (id: string, body: RunPipelineRequest) =>
      unwrap(client.POST("/v1/pipelines/{id}/run", { params: { path: { id } }, body })),
    startPipelineRun: (id: string, body: RunPipelineRequest) =>
      unwrap(client.POST("/v1/pipelines/{id}/runs", { params: { path: { id } }, body })),
    listPipelineRuns: (id: string, cursor?: string) =>
      unwrap(
        client.GET("/v1/pipelines/{id}/runs", {
          params: { path: { id }, query: pageQuery(cursor) },
        }),
      ),
    getPipelineRun: (runId: string) =>
      unwrap(client.GET("/v1/pipeline-runs/{id}", { params: { path: { id: runId } } })),
    resumePipelineRun: (runId: string, body: ResumePipelineRunRequest = {}) =>
      unwrap(
        client.POST("/v1/pipeline-runs/{id}/resume", { params: { path: { id: runId } }, body }),
      ),
    cancelPipelineRun: (runId: string) =>
      unwrap(client.POST("/v1/pipeline-runs/{id}/cancel", { params: { path: { id: runId } } })),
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
    updatePrism: (id: string, body: PrismTypes.UpdatePrismRequest) =>
      unwrap(client.PATCH("/v1/prisms/{id}", { params: { path: { id } }, body })),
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
    listPrismShareDirectory: (id: string) =>
      unwrap(client.GET("/v1/prisms/{id}/share-directory", { params: { path: { id } } })),
    upsertPrismGrant: (id: string, body: PrismTypes.UpsertPrismGrantRequest) =>
      unwrap(client.POST("/v1/prisms/{id}/grants", { params: { path: { id } }, body })),
    deletePrismGrant: (id: string, principalId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/prisms/{id}/grants/{principalId}", {
          params: { path: { id, principalId } },
        }),
      ),
    listPrismComments: (id: string) =>
      unwrap(client.GET("/v1/prisms/{id}/comments", { params: { path: { id } } })),
    createPrismComment: (id: string, body: PrismTypes.CreatePrismCommentRequest) =>
      unwrap(client.POST("/v1/prisms/{id}/comments", { params: { path: { id } }, body })),
    updatePrismComment: (
      id: string,
      commentId: string,
      body: PrismTypes.UpdatePrismCommentRequest,
    ) =>
      unwrap(
        client.PATCH("/v1/prisms/{id}/comments/{comment_id}", {
          params: { path: { id, comment_id: commentId } },
          body,
        }),
      ),
    deletePrismComment: (id: string, commentId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/prisms/{id}/comments/{comment_id}", {
          params: { path: { id, comment_id: commentId } },
        }),
      ),
    deletePrism: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/prisms/{id}", { params: { path: { id } } })),
    listBillingPlans: () => unwrap(client.GET("/v1/billing/plans")),
    getBillingCredits: () => unwrap(client.GET("/v1/billing/credits")),
    createCheckout: (body: AdminTypes.CheckoutRequest, idempotencyKey: string) =>
      unwrap(
        client.POST("/v1/billing/checkout", {
          body,
          headers: { "Idempotency-Key": idempotencyKey },
        }),
      ),

    // Admin
    listAdminUsers: () => unwrap(client.GET("/v1/admin/users")),
    inviteAdminUser: (body: AdminTypes.InviteUserRequest) =>
      unwrap(client.POST("/v1/admin/users/invite", { body })),
    offboardAdminUser: (userId: string) =>
      unwrap(client.POST("/v1/admin/users/{id}/offboard", { params: { path: { id: userId } } })),
    listAdminRoles: () => unwrap(client.GET("/v1/admin/roles")),
    listDefaultAgentChoices: () => unwrap(client.GET("/v1/admin/ai-policy/default-agents")),
    listAgentRoutingExamples: (agentId: string) =>
      unwrap(client.GET("/v1/agents/{id}/routing-examples", { params: { path: { id: agentId } } })),
    getAdminAiPolicy: () => unwrap(client.GET("/v1/admin/ai-policy")),
    updateAdminAiPolicy: (body: AdminTypes.UpdateAiPolicyRequest) =>
      unwrap(client.PATCH("/v1/admin/ai-policy", { body })),
    getAdminAiPolicyPrompts: () => unwrap(client.GET("/v1/admin/ai-policy/prompts")),
    previewAdminPrompt: (body: AdminTypes.PromptPreviewRequest) =>
      unwrap(client.POST("/v1/admin/ai-policy/prompt-preview", { body })),
    getAdminDecisionModels: () => unwrap(client.GET("/v1/admin/ai-policy/decision-models")),
    getAdminSafetyModel: () => unwrap(client.GET("/v1/admin/ai-policy/safety-model")),
    setAdminSafetyModel: (body: AdminTypes.SetSafetyModelRequest) =>
      unwrap(client.PUT("/v1/admin/ai-policy/safety-model", { body })),
    clearAdminSafetyModel: () => unwrap(client.DELETE("/v1/admin/ai-policy/safety-model")),
    testAdminSafetyModel: () => unwrap(client.POST("/v1/admin/ai-policy/safety-model/test")),
    createAdminRole: (body: AdminTypes.CreateRoleRequest) =>
      unwrap(client.POST("/v1/admin/roles", { body })),
    listAdminOrgUnits: () => unwrap(client.GET("/v1/admin/org-units")),
    createAdminOrgUnit: (body: AdminTypes.CreateOrgUnitRequest) =>
      unwrap(client.POST("/v1/admin/org-units", { body })),
    runAdminAccessCheck: (body: AdminTypes.AccessCheckRequest) =>
      unwrap(client.POST("/v1/admin/access-check", { body })),
    listAdminSso: () => unwrap(client.GET("/v1/admin/sso")),
    createAdminSso: (body: AdminTypes.CreateIdentityProviderRequest) =>
      unwrap(client.POST("/v1/admin/sso", { body })),
    verifyAdminSsoDomain: (id: string) =>
      unwrap(client.POST("/v1/admin/sso/{id}/verify-domain", { params: { path: { id } } })),
    updateAdminSso: (id: string, body: AdminTypes.UpdateIdentityProviderRequest) =>
      unwrap(client.PATCH("/v1/admin/sso/{id}", { params: { path: { id } }, body })),
    requestTenantErasure: (reason?: string) =>
      unwrap(client.POST("/v1/admin/erasure", { body: reason ? { reason } : {} })),
    // The server honours `?limit=` but the published contract omits it, so this one is raw.
    listAdminAuditEvents: (limit?: number) =>
      rawJson<AdminTypes.AuditPage>(
        limit && Number.isInteger(limit) && limit > 0
          ? `/v1/admin/audit-events?limit=${limit}`
          : "/v1/admin/audit-events",
      ),
  };
}

export type RantaiApi = ReturnType<typeof createRantaiApi>;
