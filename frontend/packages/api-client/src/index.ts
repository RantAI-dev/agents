//! DOM-free typed API client shared across Web SPA (`apps/web`) and Mobile (`apps/mobile`).
//!
//! Zero `window`, `document`, `EventSource`, or cookie globals: callers inject `fetch` and
//! optional auth headers (`Authorization: Bearer rsa_...` on mobile; `credentials: "include"` on web).

import type { paths } from "@rantai/contracts";
import createClient, { type ClientOptions } from "openapi-fetch";

export type FetchLike = (input: string | URL | Request, init?: RequestInit) => Promise<Response>;

export interface ApiClientConfig {
  baseUrl: string;
  fetch: FetchLike;
  getBearerToken?: () => Promise<string | null> | string | null;
  includeCredentials?: boolean;
}

export function createApiClient(config: ApiClientConfig) {
  const options: ClientOptions = {
    baseUrl: config.baseUrl,
    fetch: async (input) => {
      const headers = new Headers(input.headers);
      const token = config.getBearerToken ? await config.getBearerToken() : null;
      if (token) {
        headers.set("Authorization", `Bearer ${token}`);
      }
      const next = new Request(input, {
        headers,
        ...(config.includeCredentials ? { credentials: "include" } : {}),
      });
      return config.fetch(next);
    },
  };
  return createClient<paths>(options);
}

export {
  ApiRequestError,
  type ApiErrorCode,
  type FieldErrorDetail,
  NETWORK_ERROR_MESSAGE,
  errorFromEnvelope,
} from "./errors";
export { SseParser, type SseFrame, readSseStream } from "./sse";
export {
  type ChatStreamEvent,
  type ChatStreamResult,
  type McpApprovalRequest,
  REPLAY_LOST,
  type StoredTurnIds,
  decodeChatFrame,
} from "./chatStream";
export { newRunId } from "./runId";
export * from "./feedbackApi";
export * from "./imageGenerationApi";
export * from "./assetApi";
export type { InviteMotionDto, MotionFrameProof, MotionProofProblem } from "./motionApi";
export { MotionProofError } from "./motionApi";
export * from "./rantai";
