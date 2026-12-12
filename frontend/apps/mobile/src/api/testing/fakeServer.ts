// Test-only in-memory RantAI server speaking the published OpenAPI shapes over a mocked `fetch`.
// Not exported from the package entry point.

import type {
  CapabilitiesResponse,
  ChatPage,
  ChatSessionDto,
  ProjectPage,
} from "@rantai/api-client";
import type { FetchFn, SecureStoreAdapter, SecureStoreOptions } from "../../session/tokenStore";

export interface SeenRequest {
  readonly method: string;
  readonly url: URL;
  readonly authorization: string | null;
  readonly cookie: string | null;
  readonly lastEventId: string | null;
  /** From the fetch `init`, which is what the native runtime honours. */
  readonly credentials: string;
  readonly body: string;
  readonly signal: AbortSignal;
  status?: number;
}

export interface LiveStream {
  readonly request: SeenRequest;
  frame(id: string | null, event: string, data?: Record<string, unknown>): void;
  end(): void;
}

const NOW = "2026-11-28T08:30:00.000Z";
export const TENANT_ID = "0193a000-0000-7000-8000-000000000001";
export const USER_ID = "0193a000-0000-7000-8000-000000000002";
export const SESSION_ID = "0193a000-0000-7000-8000-000000000003";

function json(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });
}

function unauthenticated(): Response {
  return json(401, {
    error: { code: "unauthenticated", message: "Sign in or send a valid API key.", requestId: "r" },
  });
}

function abortError(): Error {
  return Object.assign(new Error("The operation was aborted."), { name: "AbortError" });
}

export function deferred<T = void>() {
  let resolve: (value: T) => void = () => undefined;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

export async function until(check: () => boolean, label = "condition"): Promise<void> {
  for (let i = 0; i < 200; i += 1) {
    if (check()) return;
    await new Promise((r) => setTimeout(r, 2));
  }
  throw new Error(`timed out waiting for ${label}`);
}

export class FakeRantaiServer {
  readonly seen: SeenRequest[] = [];
  readonly streams: LiveStream[] = [];
  readonly chats: ChatSessionDto[] = [];
  readonly validAccess = new Set<string>();
  currentRefresh: string | null = null;
  refreshCalls = 0;
  rotations = 0;
  /** When set, `/v1/auth/refresh` waits on it so concurrent 401s can pile up. */
  refreshGate: Promise<void> | null = null;
  /** When set, plain JSON routes wait on it before answering. */
  responseGate: Promise<void> | null = null;
  runId = "0193a000-0000-7000-8000-0000000000aa";

  activeRunId: string | null = null;
  storedMessages: readonly Record<string, unknown>[] = [];
  /** Runs that were asked before; asking one again answers 409. */
  readonly askedRunIds = new Set<string>();

  constructor(readonly origin: string) {}

  /** Mints a session the way `/v1/auth/mobile/token` would. */
  issue(tag: string): { accessToken: string; refreshToken: string } {
    const pair = { accessToken: `rsa_${tag}`, refreshToken: `rsr_${tag}` };
    this.validAccess.add(pair.accessToken);
    this.currentRefresh = pair.refreshToken;
    return pair;
  }

  requestsTo(path: string): SeenRequest[] {
    return this.seen.filter((r) => r.url.pathname === path);
  }

  readonly fetch: FetchFn = async (request, init) => {
    const seen: SeenRequest = {
      method: request.method,
      url: new URL(request.url),
      authorization: request.headers.get("Authorization"),
      cookie: request.headers.get("Cookie"),
      lastEventId: request.headers.get("Last-Event-ID"),
      credentials: init?.credentials ?? "unset",
      body: request.method === "GET" ? "" : await request.text(),
      signal: request.signal,
    };
    this.seen.push(seen);
    const response = await this.route(seen);
    seen.status = response.status;
    return response;
  };

  private authorized(seen: SeenRequest): boolean {
    const token = seen.authorization?.replace(/^Bearer /, "") ?? "";
    return this.validAccess.has(token);
  }

  private async route(seen: SeenRequest): Promise<Response> {
    if (seen.url.origin !== this.origin) return json(404, {});
    const path = seen.url.pathname;
    if (seen.method === "POST" && path === "/v1/auth/refresh") return this.refresh(seen);
    if (!this.authorized(seen)) return unauthenticated();
    if (path.endsWith("/messages") && this.askedRunIds.has(JSON.parse(seen.body).runId)) {
      return json(409, { error: { code: "conflict", message: "asked already", requestId: "r" } });
    }
    if (path.endsWith("/messages") || path.endsWith("/stream")) return this.openStream(seen);
    if (this.responseGate) await this.responseGate;
    if (seen.method === "GET" && path === "/v1/me/capabilities") {
      const body: CapabilitiesResponse = {
        tenantId: TENANT_ID,
        userId: USER_ID,
        authzEpoch: 1,
        features: { chat: true },
        permissions: ["chat.use"],
      };
      return json(200, body);
    }
    if (seen.method === "GET" && path === "/v1/projects") {
      const body: ProjectPage = {
        data: [
          {
            id: "0193a000-0000-7000-8000-0000000000b1",
            name: "Ops",
            description: "",
            instructions: "",
            createdAt: NOW,
            updatedAt: NOW,
          },
        ],
        nextCursor: null,
      };
      return json(200, body);
    }
    if (seen.method === "GET" && path === "/v1/chats") {
      const body: ChatPage = { data: this.chats.filter((c) => !c.isIncognito), nextCursor: null };
      return json(200, body);
    }
    if (seen.method === "POST" && path === "/v1/chats") {
      const input = JSON.parse(seen.body) as { title?: string; isIncognito?: boolean };
      const chat: ChatSessionDto = {
        id: `0193a000-0000-7000-8000-${String(this.chats.length).padStart(12, "0")}`,
        title: input.title ?? "New chat",
        isIncognito: input.isIncognito ?? false,
        routingMode: "fixed",
        createdAt: NOW,
        updatedAt: NOW,
        projectId: null,
        expiresAt: null,
      };
      this.chats.push(chat);
      return json(201, chat);
    }
    if (seen.method === "POST" && path.endsWith("/cancel")) {
      return json(200, { id: path.split("/")[5], status: "cancelled" });
    }
    if (seen.method === "GET" && path.startsWith("/v1/chats/")) {
      const session = this.chats.find((c) => c.id === path.split("/")[3]);
      if (session === undefined) return json(404, {});
      return json(200, { session, messages: this.storedMessages, activeRunId: this.activeRunId });
    }
    return json(404, {});
  }

  private async refresh(seen: SeenRequest): Promise<Response> {
    this.refreshCalls += 1;
    if (this.refreshGate) await this.refreshGate;
    const body = JSON.parse(seen.body || "{}") as { refreshToken?: string };
    if (this.currentRefresh === null || body.refreshToken !== this.currentRefresh) {
      return unauthenticated();
    }
    this.rotations += 1;
    const accessToken = `rsa_rot_${this.rotations}`;
    const refreshToken = `rsr_rot_${this.rotations}`;
    this.validAccess.clear();
    this.validAccess.add(accessToken);
    this.currentRefresh = refreshToken;
    return json(200, {
      sessionId: SESSION_ID,
      accessToken,
      refreshToken,
      expiresAt: "2099-01-01T00:00:00.000Z",
    });
  }

  private openStream(seen: SeenRequest): Response {
    // The client names the run; the server adopts the name.
    if (seen.method === "POST") this.runId = JSON.parse(seen.body).runId;
    const encoder = new TextEncoder();
    let controller: ReadableStreamDefaultController<Uint8Array> | null = null;
    let closed = false;
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        controller = c;
      },
    });
    seen.signal.addEventListener(
      "abort",
      () => {
        if (closed) return;
        closed = true;
        controller?.error(abortError());
      },
      { once: true },
    );
    this.streams.push({
      request: seen,
      frame(id, event, data = {}) {
        if (closed) return;
        const idLine = id === null ? "" : `id: ${id}\n`;
        controller?.enqueue(
          encoder.encode(`${idLine}event: ${event}\ndata: ${JSON.stringify(data)}\n\n`),
        );
      },
      end() {
        if (closed) return;
        closed = true;
        controller?.close();
      },
    });
    return new Response(body, {
      status: 200,
      headers: { "Content-Type": "text/event-stream", "x-run-id": this.runId },
    });
  }
}

/** Routes each origin to its own fake server, like separate physical deployments. */
export function multiOriginFetch(...servers: FakeRantaiServer[]): FetchFn {
  return (request, init) => {
    const origin = new URL(request.url).origin;
    const server = servers.find((s) => s.origin === origin);
    if (server === undefined) return Promise.resolve(json(502, {}));
    return server.fetch(request, init);
  };
}

export class MemorySecureStore implements SecureStoreAdapter {
  readonly items = new Map<string, string>();
  async getItem(key: string, options: SecureStoreOptions): Promise<string | null> {
    return this.items.get(`${options.keychainService}|${key}`) ?? null;
  }
  async setItem(key: string, value: string, options: SecureStoreOptions): Promise<void> {
    this.items.set(`${options.keychainService}|${key}`, value);
  }
  async deleteItem(key: string, options: SecureStoreOptions): Promise<void> {
    this.items.delete(`${options.keychainService}|${key}`);
  }
  values(): string[] {
    return [...this.items.values()];
  }
}
