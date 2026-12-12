import type { paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";
import type * as AdminTypes from "./adminTypes";

type OpenApiClient = ReturnType<typeof createClient<paths>>;

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

/**
 * The router admin surface (try, saved tests, runs, and examples with their previews), and the
 * agents a person turned off so that Auto skips them.
 */
export function createRoutingMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
  pageQuery: (cursor?: string) => { cursor?: string },
) {
  return {
    listOffAgents: () => unwrap(client.GET("/v1/me/off-agents")),
    turnAgentOff: (id: string) =>
      unwrapEmpty(client.PUT("/v1/me/off-agents/{id}", { params: { path: { id } } })),
    turnAgentOn: (id: string) =>
      unwrapEmpty(client.DELETE("/v1/me/off-agents/{id}", { params: { path: { id } } })),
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
    listDefaultAgentChoices: () => unwrap(client.GET("/v1/admin/ai-policy/default-agents")),
    listAgentRoutingExamples: (agentId: string) =>
      unwrap(client.GET("/v1/agents/{id}/routing-examples", { params: { path: { id: agentId } } })),
  };
}
