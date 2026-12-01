import type { paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";
import type * as McpTypes from "./mcpTypes";

type OpenApiClient = ReturnType<typeof createClient<paths>>;

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

export function createMcpMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
  pageQuery: (cursor?: string) => { cursor?: string },
) {
  return {
    listMcpServers: (cursor?: string) =>
      unwrap(client.GET("/v1/mcp/servers", { params: { query: pageQuery(cursor) } })),
    createMcpServer: (body: McpTypes.CreateMcpServerRequest) =>
      unwrap(client.POST("/v1/mcp/servers", { body })),
    updateMcpServer: (id: string, body: McpTypes.UpdateMcpServerRequest) =>
      unwrap(client.PATCH("/v1/mcp/servers/{id}", { params: { path: { id } }, body })),
    deleteMcpServer: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/mcp/servers/{id}", { params: { path: { id } } })),
    syncMcpServer: (id: string) =>
      unwrap(client.POST("/v1/mcp/servers/{id}/sync", { params: { path: { id } } })),
    testMcpServer: (id: string) =>
      unwrap(client.POST("/v1/mcp/servers/{id}/test", { params: { path: { id } } })),
    updateMcpTool: (serverId: string, toolId: string, body: McpTypes.UpdateMcpToolRequest) =>
      unwrap(
        client.PATCH("/v1/mcp/servers/{id}/tools/{tool_id}", {
          params: { path: { id: serverId, tool_id: toolId } },
          body,
        }),
      ),
    previewMcpTool: (serverId: string, toolId: string, body: McpTypes.McpPreviewRequest) =>
      unwrap(
        client.POST("/v1/mcp/servers/{id}/tools/{tool_id}/preview", {
          params: { path: { id: serverId, tool_id: toolId } },
          body,
        }),
      ),
    getMcpConnection: (serverId: string) =>
      unwrap(client.GET("/v1/mcp/servers/{id}/connection", { params: { path: { id: serverId } } })),
    putMcpConnection: (serverId: string, body: McpTypes.UpsertMcpConnectionRequest) =>
      unwrap(
        client.PUT("/v1/mcp/servers/{id}/connection", {
          params: { path: { id: serverId } },
          body,
        }),
      ),
    deleteMcpConnection: (serverId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/mcp/servers/{id}/connection", { params: { path: { id: serverId } } }),
      ),
    startMcpOAuth: (serverId: string, body: McpTypes.StartMcpOauthRequest = {}) =>
      unwrap(
        client.POST("/v1/mcp/servers/{id}/oauth/start", {
          params: { path: { id: serverId } },
          body,
        }),
      ),
    listMcpCatalog: () => unwrap(client.GET("/v1/mcp/catalog")),
    connectMcpCatalog: (catalogId: string) =>
      unwrap(
        client.POST("/v1/mcp/catalog/{catalog_id}/connect", {
          params: { path: { catalog_id: catalogId } },
        }),
      ),
    listMcpServerShareDirectory: (serverId: string) =>
      unwrap(
        client.GET("/v1/mcp/servers/{id}/share-directory", {
          params: { path: { id: serverId } },
        }),
      ),
    listMcpServerGrants: (serverId: string) =>
      unwrap(client.GET("/v1/mcp/servers/{id}/grants", { params: { path: { id: serverId } } })),
    upsertMcpServerGrant: (serverId: string, body: McpTypes.UpsertMcpGrantRequest) =>
      unwrap(
        client.POST("/v1/mcp/servers/{id}/grants", {
          params: { path: { id: serverId } },
          body,
        }),
      ),
    deleteMcpServerGrant: (serverId: string, principalId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/mcp/servers/{id}/grants/{principal_id}", {
          params: { path: { id: serverId, principal_id: principalId } },
        }),
      ),
    listMcpDelegations: (serverId: string) =>
      unwrap(
        client.GET("/v1/mcp/servers/{id}/delegations", { params: { path: { id: serverId } } }),
      ),
    createMcpDelegation: (serverId: string, body: McpTypes.CreateMcpDelegationRequest) =>
      unwrap(
        client.POST("/v1/mcp/servers/{id}/delegations", {
          params: { path: { id: serverId } },
          body,
        }),
      ),
    revokeMcpDelegation: (serverId: string, delegationId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/mcp/servers/{id}/delegations/{delegation_id}", {
          params: { path: { id: serverId, delegation_id: delegationId } },
        }),
      ),
    listMcpRequests: (opts?: { state?: string; cursor?: string; limit?: number }) =>
      unwrap(
        client.GET("/v1/mcp/requests", {
          params: {
            query: {
              ...(opts?.state ? { state: opts.state } : {}),
              ...(opts?.cursor ? { cursor: opts.cursor } : {}),
              ...(opts?.limit ? { limit: opts.limit } : {}),
            },
          },
        }),
      ),
    getMcpRequest: (id: string) =>
      unwrap(client.GET("/v1/mcp/requests/{id}", { params: { path: { id } } })),
    decideMcpRequest: (id: string, body: McpTypes.McpDecisionRequest) =>
      unwrap(client.POST("/v1/mcp/requests/{id}/decision", { params: { path: { id } }, body })),
    executeMcpRequest: (id: string, body: McpTypes.McpExecuteRequest = {}) =>
      unwrap(client.POST("/v1/mcp/requests/{id}/execute", { params: { path: { id } }, body })),
    listMcpApprovals: (cursor?: string) =>
      unwrap(client.GET("/v1/mcp/approvals", { params: { query: pageQuery(cursor) } })),
    createMcpApproval: (body: McpTypes.CreateApprovalRequest) =>
      unwrap(client.POST("/v1/mcp/approvals", { body })),
    verifyMcpApproval: (body: McpTypes.VerifyApprovalRequest) =>
      unwrap(client.POST("/v1/mcp/approvals/verify", { body })),
    getMcpPolicy: () => unwrap(client.GET("/v1/mcp/policy")),
    getAdminMcpPolicy: () => unwrap(client.GET("/v1/admin/mcp-policy")),
    updateAdminMcpPolicy: (body: McpTypes.UpdateMcpPolicyRequest) =>
      unwrap(client.PATCH("/v1/admin/mcp-policy", { body })),
    updateMyMcpPreferences: (serverId: string, body: McpTypes.UpdateMyMcpPreferencesRequest) =>
      unwrap(
        client.PUT("/v1/mcp/servers/{id}/my-preferences", {
          params: { path: { id: serverId } },
          body,
        }),
      ),
    getWorkspaceFeatures: () => unwrap(client.GET("/v1/workspace/features")),
    getAdminWorkspaceFeatures: () => unwrap(client.GET("/v1/admin/workspace-features")),
    updateAdminWorkspaceFeatures: (body: McpTypes.UpdateWorkspaceFeaturesRequest) =>
      unwrap(client.PATCH("/v1/admin/workspace-features", { body })),
    listAgentMcpProfiles: (agentId: string) =>
      unwrap(
        client.GET("/v1/agents/{id}/mcp-profiles", {
          params: { path: { id: agentId } },
        }),
      ),
    upsertAgentMcpProfile: (
      agentId: string,
      serverId: string,
      body: McpTypes.UpsertAgentMcpProfileRequest,
    ) =>
      unwrap(
        client.PUT("/v1/agents/{id}/mcp-profiles/{server_id}", {
          params: { path: { id: agentId, server_id: serverId } },
          body,
        }),
      ),
    deleteAgentMcpProfile: (agentId: string, serverId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/agents/{id}/mcp-profiles/{server_id}", {
          params: { path: { id: agentId, server_id: serverId } },
        }),
      ),
  };
}
