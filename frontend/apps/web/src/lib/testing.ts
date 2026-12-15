// Test-only helpers: a scripted fetch that records requests and answers with contract shapes.

import { type RantaiApi, apiWithFetch } from "./api";

export interface SeenRequest {
  method: string;
  path: string;
  headers: Headers;
  body: unknown;
}

export type Responder = (req: SeenRequest) => Response | Promise<Response>;

export function json(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json", ...headers },
  });
}

export function sse(chunks: string[], headers: Record<string, string> = {}): Response {
  const enc = new TextEncoder();
  const body = new ReadableStream<Uint8Array>({
    start(controller) {
      for (const c of chunks) controller.enqueue(enc.encode(c));
      controller.close();
    },
  });
  return new Response(body, {
    status: 200,
    headers: { "Content-Type": "text/event-stream", ...headers },
  });
}

export function errorEnvelope(
  status: number,
  code: string,
  message: string,
  details?: Record<string, unknown>,
): Response {
  return json(
    { error: { code, message, requestId: "req-test", ...(details ? { details } : {}) } },
    status,
  );
}

export function mockApi(respond: Responder): { api: RantaiApi; seen: SeenRequest[] } {
  const seen: SeenRequest[] = [];
  const api = apiWithFetch(async (input) => {
    const req = input instanceof Request ? input : new Request(String(input));
    const url = new URL(req.url);
    const text = req.method === "GET" ? "" : await req.text();
    const entry: SeenRequest = {
      method: req.method,
      path: `${url.pathname}${url.search}`,
      headers: req.headers,
      body: text ? JSON.parse(text) : null,
    };
    seen.push(entry);
    return respond(entry);
  });
  return { api, seen };
}
