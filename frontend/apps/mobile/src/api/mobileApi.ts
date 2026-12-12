//! Live typed API facade for one server origin and one signed-in account.
//!
//! Transport is bearer-only: `createRantaiApi` runs with cookies omitted, and every request goes
//! through `withBearerRefresh`, which attaches the RAM-only `rsa_` token for this origin and, on a
//! 401, performs one coalesced `rsr_` rotation and retries once. Closing the facade (account or
//! origin switch, sign-out) aborts every open stream and turns late responses into
//! `StaleSessionError` so they can never mutate the next account's state.

import {
  ApiRequestError,
  type CapabilitiesResponse,
  type ChatDetailDto,
  type ChatPage,
  type ChatSessionDto,
  type ChatStreamEvent,
  type ChatStreamResult,
  type CreateProjectRequest,
  type FetchLike,
  type ProjectDto,
  type ProjectPage,
  type RantaiApi,
  createRantaiApi,
  errorFromEnvelope,
} from "@rantai/api-client";
import type { components } from "@rantai/contracts";
import type { ServerOrigin } from "../session/origin";
import { type FetchFn, type OriginSessionStore, withBearerRefresh } from "../session/tokenStore";

export type AuthState = "signed_in" | "auth_required";

/** A response or event arrived after the facade was closed for an account or origin switch. */
export class StaleSessionError extends Error {
  override readonly name = "StaleSessionError";
}

export interface MobileApiConfig {
  readonly store: OriginSessionStore;
  readonly fetch: FetchFn;
  /** Fired once when a request is still 401 after the single refresh attempt. */
  readonly onAuthRequired?: (origin: ServerOrigin) => void;
}

export interface CreateChatInput {
  readonly title?: string;
  readonly isIncognito?: boolean;
  readonly projectId?: string;
}

export type ChatEventHandler = (event: ChatStreamEvent) => void;

type Schemas = components["schemas"];
export type PrismDetailDto = Schemas["PrismDetailDto"];
export type PreviewUrlRequest = Schemas["PreviewUrlRequest"];
export type PreviewUrlResponse = Schemas["PreviewUrlResponse"];
export type CreatePublicLinkRequest = Schemas["CreatePublicLinkRequest"];
export type PublicLinkResponse = Schemas["PublicLinkResponse"];

interface RawResult<T> {
  readonly data?: T;
  readonly error?: unknown;
  readonly response: Response;
}

/** For contract endpoints `RantaiApi` has no helper for yet; same error mapping as its own. */
async function rawData<T>(call: Promise<RawResult<T>>): Promise<T> {
  const result = await call;
  if (!result.response.ok || result.data === undefined) {
    throw errorFromEnvelope(result.response.status, result.error ?? null);
  }
  return result.data;
}

function toRequest(input: string | URL | Request, init?: RequestInit): Request {
  if (input instanceof Request) return init === undefined ? input : new Request(input, init);
  return new Request(typeof input === "string" ? input : input.href, init);
}

function isAbort(err: unknown): boolean {
  return err instanceof Error && err.name === "AbortError";
}

export class MobileApi {
  readonly origin: ServerOrigin;
  private readonly api: RantaiApi;
  private readonly store: OriginSessionStore;
  private readonly onAuthRequired: ((origin: ServerOrigin) => void) | undefined;
  private readonly controllers = new Set<AbortController>();
  private closed = false;
  private auth: AuthState = "signed_in";

  constructor(config: MobileApiConfig) {
    this.store = config.store;
    this.origin = config.store.origin;
    this.onAuthRequired = config.onAuthRequired;
    const authed = withBearerRefresh(config.store, config.fetch);
    const fetch: FetchLike = (input, init) => authed(toRequest(input, init));
    // No `getBearerToken`: `withBearerRefresh` owns the header so the retry can swap tokens.
    this.api = createRantaiApi({ baseUrl: this.origin, fetch, includeCredentials: false });
  }

  get authState(): AuthState {
    return this.auth;
  }

  get isClosed(): boolean {
    return this.closed;
  }

  /** Number of streams currently open through this facade. */
  get activeStreams(): number {
    return this.controllers.size;
  }

  fetchCapabilities(): Promise<CapabilitiesResponse> {
    return this.call(() => this.api.getCapabilities());
  }

  listProjects(cursor?: string): Promise<ProjectPage> {
    return this.call(() => this.api.listProjects(cursor));
  }

  createProject(input: CreateProjectRequest): Promise<ProjectDto> {
    return this.call(() => this.api.createProject(input));
  }

  deleteProject(projectId: string): Promise<void> {
    return this.call(() => this.api.deleteProject(projectId));
  }

  getPrism(prismId: string): Promise<PrismDetailDto> {
    const path = { params: { path: { id: prismId } } };
    return this.call(() => rawData(this.api.raw.GET("/v1/prisms/{id}", path)));
  }

  /** Short-lived signed URL on the separate content origin; never carries this API's bearer. */
  createPrismPreviewUrl(prismId: string, body: PreviewUrlRequest): Promise<PreviewUrlResponse> {
    const init = { params: { path: { id: prismId } }, body };
    return this.call(() => rawData(this.api.raw.POST("/v1/prisms/{id}/preview-url", init)));
  }

  createPublicLink(
    prismId: string,
    body: CreatePublicLinkRequest = {},
  ): Promise<PublicLinkResponse> {
    const init = { params: { path: { id: prismId } }, body };
    return this.call(() => rawData(this.api.raw.POST("/v1/prisms/{id}/public-links", init)));
  }

  listChats(cursor?: string): Promise<ChatPage> {
    return this.call(() => this.api.listChats(cursor));
  }

  getChat(chatId: string): Promise<ChatDetailDto> {
    return this.call(() => this.api.getChat(chatId));
  }

  createChat(input: CreateChatInput = {}): Promise<ChatSessionDto> {
    return this.call(() =>
      this.api.createChat({
        ...(input.title !== undefined ? { title: input.title } : {}),
        ...(input.isIncognito !== undefined ? { isIncognito: input.isIncognito } : {}),
        ...(input.projectId !== undefined ? { projectId: input.projectId } : {}),
      }),
    );
  }

  /** Posts a message and streams the run, named by the caller so that it can be stopped at once. Abort with `signal`, or by closing the facade. */
  sendMessageStream(
    chatId: string,
    content: string,
    runId: string,
    onEvent: ChatEventHandler,
    signal?: AbortSignal,
  ): Promise<ChatStreamResult> {
    return this.stream(signal, onEvent, (guarded, s) =>
      this.api.sendChatMessageStream(chatId, { content, runId }, guarded, s),
    );
  }

  /** Stops a run on the server; leaving the stream alone lets it finish. */
  async cancelRun(chatId: string, runId: string): Promise<void> {
    await this.call(() => this.api.cancelChatRun(chatId, runId));
  }

  /** Replays a run after `lastEventId` via the `Last-Event-ID` header (never a query string). */
  resumeRunStream(
    chatId: string,
    runId: string,
    lastEventId: string | null,
    onEvent: ChatEventHandler,
    signal?: AbortSignal,
  ): Promise<ChatStreamResult> {
    return this.stream(signal, onEvent, (guarded, s) =>
      this.api.resumeChatStream(chatId, runId, lastEventId, guarded, s),
    );
  }

  /** Aborts every open stream and fences late results. The store's RAM token is dropped too. */
  close(): void {
    if (this.closed) return;
    this.closed = true;
    for (const controller of this.controllers) controller.abort();
    this.controllers.clear();
    this.store.suspend();
  }

  private assertOpen(): void {
    if (this.closed) throw new StaleSessionError("API session was closed");
  }

  private async call<T>(run: () => Promise<T>): Promise<T> {
    this.assertOpen();
    let value: T;
    try {
      value = await run();
    } catch (err) {
      this.assertOpen();
      this.noteAuthFailure(err);
      throw err;
    }
    this.assertOpen();
    this.auth = "signed_in";
    return value;
  }

  private async stream(
    external: AbortSignal | undefined,
    onEvent: ChatEventHandler,
    run: (guarded: ChatEventHandler, signal: AbortSignal) => Promise<ChatStreamResult>,
  ): Promise<ChatStreamResult> {
    this.assertOpen();
    const controller = new AbortController();
    const forward = () => controller.abort();
    if (external?.aborted) controller.abort();
    external?.addEventListener("abort", forward, { once: true });
    this.controllers.add(controller);
    const guarded: ChatEventHandler = (event) => {
      if (!this.closed && !controller.signal.aborted) onEvent(event);
    };
    try {
      const result = await run(guarded, controller.signal);
      this.assertOpen();
      return result;
    } catch (err) {
      this.assertOpen();
      if (!isAbort(err)) this.noteAuthFailure(err);
      throw err;
    } finally {
      external?.removeEventListener("abort", forward);
      this.controllers.delete(controller);
    }
  }

  private noteAuthFailure(err: unknown): void {
    if (!(err instanceof ApiRequestError) || !err.isUnauthenticated) return;
    if (this.auth === "auth_required") return;
    this.auth = "auth_required";
    this.store.suspend();
    this.onAuthRequired?.(this.origin);
  }
}
