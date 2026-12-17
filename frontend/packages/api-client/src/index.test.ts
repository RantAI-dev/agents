import { describe, expect, test } from "bun:test";
import { createApiClient, errorFromEnvelope } from "./index";

describe("createApiClient (DOM-free)", () => {
  test("injects Authorization Bearer header when token provider returns a token", async () => {
    const seenAuth: Array<string | null> = [];
    const client = createApiClient({
      baseUrl: "https://api.example.test",
      getBearerToken: () => "rsa_test_token_123",
      fetch: async (input) => {
        const req = input instanceof Request ? input : new Request(String(input));
        seenAuth.push(req.headers.get("Authorization"));
        return new Response(
          JSON.stringify({
            status: "ok",
            edition: "onprem",
            version: "0.1.0",
            checkedAt: "2026-11-28T00:00:00.000Z",
            sandbox: { hasKvm: true, hasRunsc: false, selectedDriver: "cube_sandbox_kvm" },
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      },
    });

    const res = await client.GET("/v1/health");
    expect(seenAuth).toEqual(["Bearer rsa_test_token_123"]);
    expect(res.data?.status).toBe("ok");
  });
});

import { ApiRequestError, type ChatStreamEvent, SseParser, createRantaiApi } from "./index";

interface Seen {
  url: string;
  method: string;
  headers: Headers;
  credentials: string;
  body: string;
}

function json(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });
}

function mockApi(respond: (req: Seen) => Response | Promise<Response>, cookie = true) {
  const seen: Seen[] = [];
  const api = createRantaiApi({
    baseUrl: "https://app.example.test",
    includeCredentials: cookie,
    fetch: async (input, init) => {
      const req = input instanceof Request ? input : new Request(String(input));
      const entry: Seen = {
        url: req.url,
        method: req.method,
        headers: req.headers,
        credentials: init?.credentials ?? "unset",
        body: req.method === "GET" ? "" : await req.text(),
      };
      seen.push(entry);
      return respond(entry);
    },
  });
  return { api, seen };
}

/** Streams the given strings as separate network chunks. */
function chunked(parts: string[], headers: Record<string, string> = {}): Response {
  const enc = new TextEncoder();
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const p of parts) controller.enqueue(enc.encode(p));
      controller.close();
    },
  });
  return new Response(body, {
    status: 200,
    headers: { "Content-Type": "text/event-stream", ...headers },
  });
}

const RUN = "0193b5c2-0000-7000-8000-000000000001";

describe("errorFromEnvelope", () => {
  test("keeps a code the registry doesn't know yet, and falls back to the status's code", () => {
    const err = errorFromEnvelope(403, {
      error: { code: "motion_review_paused", message: "Paused.", requestId: "r" },
    });
    expect(err.serverCode).toBe("motion_review_paused");
    expect(err.code).not.toBe("motion_review_paused");
    expect(err.status).toBe(403);
    expect(errorFromEnvelope(500, null).serverCode).toBeNull();
  });
});

describe("SseParser", () => {
  test("reassembles frames split mid-line and across CRLF boundaries", () => {
    const p = new SseParser();
    expect(p.push(`id: ${RUN}:1\nevent: del`)).toEqual([]);
    expect(p.push('ta\ndata: {"kind":"message_delta","text":"Hel"}\r')).toEqual([]);
    const frames = p.push(
      '\n\r\n: keep-alive comment\n\nevent: done\ndata: {"kind":"run_completed"}\n\n',
    );
    expect(frames).toEqual([
      { id: `${RUN}:1`, event: "delta", data: '{"kind":"message_delta","text":"Hel"}' },
      { id: null, event: "done", data: '{"kind":"run_completed"}' },
    ]);
  });

  test("joins multi-line data, and drops a final frame that was cut off", () => {
    const joined = [{ id: null, event: "message", data: "a\nb" }];
    expect(new SseParser().push("data: a\ndata: b\n\n")).toEqual(joined);
    for (const cut of ["data: a\ndata: b\n", 'id: r:2\nevent: delta\ndata: {"te']) {
      const p = new SseParser();
      expect(p.push(cut)).toEqual([]);
      expect(p.end()).toEqual([]);
    }
    // A lone CR at the very end is a whole line break.
    const p = new SseParser();
    expect(p.push("data: a\rdata: b\r\r")).toEqual([]);
    expect(p.end()).toEqual(joined);
  });
});

describe("createRantaiApi", () => {
  test("sendChatMessageStream decodes chunked deltas, done, and the Last-Event-ID cursor", async () => {
    const { api, seen } = mockApi(() =>
      chunked(
        [
          `id: ${RUN}:1\nevent: delta\ndata: {"kind":"message_delta","te`,
          'xt":"hi"}\n\n',
          `id: ${RUN}:2\nevent: delta\ndata: {"kind":"message_delta","text":"Echo: "}\n\nid: ${RUN}:3\n`,
          'event: delta\ndata: {"kind":"message_delta","text":"hi"}\n\nevent: done\ndata: {"kind":"run_completed"}\n\n',
        ],
        { "x-run-id": RUN },
      ),
    );
    const events: ChatStreamEvent[] = [];
    const result = await api.sendChatMessageStream("chat-1", { content: "hi" }, (e) =>
      events.push(e),
    );

    expect(events.map((e) => (e.type === "delta" ? e.text : e.type))).toEqual([
      "hi",
      "Echo: ",
      "hi",
      "done",
    ]);
    expect(result).toEqual({ runId: RUN, lastEventId: `${RUN}:3`, outcome: "done" });
    const req = seen[0];
    expect(req?.method).toBe("POST");
    expect(req?.url).toBe("https://app.example.test/v1/chats/chat-1/messages");
    expect(req?.headers.get("Accept")).toBe("text/event-stream");
    expect(req?.credentials).toBe("include");
    expect(JSON.parse(req?.body ?? "{}")).toEqual({ content: "hi" });
  });

  test("resumeChatStream sends the cursor as a Last-Event-ID header, never in the query", async () => {
    const { api, seen } = mockApi(() =>
      chunked(['event: done\ndata: {"kind":"run_completed"}\n\n']),
    );
    const result = await api.resumeChatStream("chat-1", RUN, `${RUN}:2`, () => undefined);
    expect(result.outcome).toBe("done");
    expect(seen[0]?.headers.get("Last-Event-ID")).toBe(`${RUN}:2`);
    expect(seen[0]?.url).toBe(`https://app.example.test/v1/chats/chat-1/runs/${RUN}/stream`);
  });

  test("a failed run reports its reason and outcome", async () => {
    const { api } = mockApi(() =>
      chunked([`id: ${RUN}:1\nevent: failed\ndata: {"kind":"run_failed","reason":"timeout"}\n\n`]),
    );
    const events: ChatStreamEvent[] = [];
    const result = await api.sendChatMessageStream("c", { content: "x" }, (e) => events.push(e));
    expect(events).toEqual([{ type: "failed", id: `${RUN}:1`, reason: "timeout" }]);
    expect(result.outcome).toBe("failed");
  });

  test("login posts credentials in the JSON body with cookie credentials", async () => {
    const { api, seen } = mockApi(() =>
      json({
        userId: "u-1",
        tenantId: "t-1",
        displayName: "Shiro",
        sessionId: "s-1",
      }),
    );
    const res = await api.login({ email: "shiro@acme.co", password: "hunter22" });
    expect(res.displayName).toBe("Shiro");
    expect(seen[0]?.url).toBe("https://app.example.test/v1/auth/login");
    expect(seen[0]?.url).not.toContain("password");
    expect(seen[0]?.credentials).toBe("include");
    expect(JSON.parse(seen[0]?.body ?? "{}")).toEqual({
      email: "shiro@acme.co",
      password: "hunter22",
    });
  });

  test("discoverSso returns the IdP route", async () => {
    const { api, seen } = mockApi(() =>
      json({ mode: "oidc", issuerUrl: "https://login.acme.co", clientId: "c", providerId: null }),
    );
    const res = await api.discoverSso("dina@acme.co");
    expect(res.mode).toBe("oidc");
    expect(JSON.parse(seen[0]?.body ?? "{}")).toEqual({ email: "dina@acme.co" });
  });

  test("createCheckout sends the Idempotency-Key header", async () => {
    const { api, seen } = mockApi(() =>
      json({
        orderId: "o-1",
        externalOrderId: "ext-1",
        amount: { amount: 199000, currency: "IDR" },
        creditsGranted: 0,
        status: "pending",
      }),
    );
    const res = await api.createCheckout({ kind: "plan", tier: "pro" }, "idem-123");
    expect(res.amount).toEqual({ amount: 199000, currency: "IDR" });
    expect(seen[0]?.headers.get("Idempotency-Key")).toBe("idem-123");
  });

  test("putPrismCommentPlacement sends its required Idempotency-Key header", async () => {
    const { api, seen } = mockApi(() =>
      json({
        version: 2,
        anchor: { schema: 1 },
        mappingState: "manually_pinned",
        placementRevision: 1,
        provenance: {},
        updatedAt: "2026-12-16T10:00:00.000Z",
      }),
    );
    const placed = await api.putPrismCommentPlacement(
      "p-1",
      "root-1",
      2,
      { anchor: { schema: 1 }, expectedPlacementRevision: 0 },
      "repin-key-7",
    );
    expect(placed.placementRevision).toBe(1);
    expect(seen[0]?.method).toBe("PUT");
    expect(seen[0]?.url).toBe(
      "https://app.example.test/v1/prisms/p-1/comments/root-1/placements/2",
    );
    expect(seen[0]?.headers.get("Idempotency-Key")).toBe("repin-key-7");
    expect(JSON.parse(seen[0]?.body ?? "{}")).toEqual({
      anchor: { schema: 1 },
      expectedPlacementRevision: 0,
    });
  });

  test("maps the error envelope to ApiRequestError", async () => {
    const { api } = mockApi(() =>
      json(
        { error: { code: "unauthenticated", message: "Sign in again.", requestId: "req-9" } },
        401,
      ),
    );
    const err = await api.login({ email: "a@b.co", password: "x" }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiRequestError);
    const e = err as ApiRequestError;
    expect([e.status, e.code, e.message, e.requestId]).toEqual([
      401,
      "unauthenticated",
      "Sign in again.",
      "req-9",
    ]);
    expect(e.isUnauthenticated).toBe(true);
  });

  test("empty error bodies fall back to the registry message for the status", async () => {
    const { api } = mockApi(() => new Response(null, { status: 403 }));
    const err = (await api.listAdminUsers().catch((e: unknown) => e)) as ApiRequestError;
    expect(err.code).toBe("permission_denied");
    expect(err.message).toBe("You do not have permission to do this.");
  });

  test("transport failures become network_error", async () => {
    const { api } = mockApi(() => {
      throw new TypeError("fetch failed");
    });
    const err = (await api.listChats().catch((e: unknown) => e)) as ApiRequestError;
    expect(err.code).toBe("network_error");
    expect(err.status).toBe(0);
    const streamErr = (await api
      .sendChatMessageStream("c", { content: "x" }, () => undefined)
      .catch((e: unknown) => e)) as ApiRequestError;
    expect(streamErr.code).toBe("network_error");
  });

  test("bearer mode sets Authorization and omits cookie credentials", async () => {
    const seen: Request[] = [];
    const modes: Array<string | undefined> = [];
    const api = createRantaiApi({
      baseUrl: "https://api.example.test",
      getBearerToken: () => "rsa_mobile",
      fetch: async (input, init) => {
        seen.push(input as Request);
        modes.push(init?.credentials);
        return json({ data: [], nextCursor: null });
      },
    });
    await api.listProjects("cur-1");
    expect(seen[0]?.headers.get("Authorization")).toBe("Bearer rsa_mobile");
    expect(modes).toEqual(["omit"]);
    expect(seen[0]?.url).toBe("https://api.example.test/v1/projects?cursor=cur-1");
  });

  test("deleteMemory resolves on 204 and listAdminAuditEvents passes limit", async () => {
    const { api, seen } = mockApi((req) =>
      req.method === "DELETE"
        ? new Response(null, { status: 204 })
        : json({ data: [], nextCursor: null }),
    );
    await expect(api.deleteMemory("m-1")).resolves.toBeUndefined();
    await api.listAdminAuditEvents(25);
    expect(seen[1]?.url).toBe("https://app.example.test/v1/admin/audit-events?limit=25");
  });
});
