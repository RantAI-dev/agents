import type { components, paths } from "@rantai/contracts";
import type createClient from "openapi-fetch";

type OpenApiClient = ReturnType<typeof createClient<paths>>;

interface FetchResult<T> {
  data?: T;
  error?: unknown;
  response: Response;
}

export type AnswerScoreDto = components["schemas"]["AnswerScoreDto"];
export type ScoreReason = components["schemas"]["ScoreReason"];
export type AgentFeedbackDto = components["schemas"]["AgentFeedbackDto"];

/** What a reader says about an answer, and what an agent's editors see of it and of its usage. */
export function createFeedbackMethods(
  client: OpenApiClient,
  unwrap: <T>(call: Promise<FetchResult<T>>) => Promise<T>,
  unwrapEmpty: (call: Promise<FetchResult<unknown>>) => Promise<void>,
) {
  const path = (id: string, messageId: string) => ({
    params: { path: { id, message_id: messageId } },
  });
  return {
    scoreAnswer: (chatId: string, messageId: string, score: AnswerScoreDto) =>
      unwrapEmpty(
        client.PUT("/v1/chats/{id}/messages/{message_id}/score", {
          ...path(chatId, messageId),
          body: score,
        }),
      ),
    removeAnswerScore: (chatId: string, messageId: string) =>
      unwrapEmpty(
        client.DELETE("/v1/chats/{id}/messages/{message_id}/score", path(chatId, messageId)),
      ),
    getAgentFeedback: (id: string, days: number) =>
      unwrap(client.GET("/v1/agents/{id}/feedback", { params: { path: { id }, query: { days } } })),
    getAgentAnalytics: (id: string) =>
      unwrap(client.GET("/v1/agents/{id}/analytics", { params: { path: { id } } })),
  };
}
