// Test-only: the contract routes the screens need on top of `FakeRantaiServer` (projects
// create/delete, Prism preview and share, SSO discovery, PKCE code exchange). Not exported.

import type { ChatSessionDto, ProjectDto } from "@rantai/api-client";
import { type FakeRantaiServer, SESSION_ID } from "../../api/testing/fakeServer";
import { computeCodeChallenge } from "../../auth/pkce";
import type { DevicePushToken, PushDeviceApi } from "../../push/pushRegistry";
import type { ServerOrigin } from "../../session/origin";
import type { FetchFn } from "../../session/tokenStore";

export const PRISM_ID = "0193a000-0000-7000-8000-0000000000d1";
export const CONTENT_ORIGIN = "https://content.rantai-preview.net";
const NOW = "2026-11-28T08:30:00.000Z";

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

export interface Authorization {
  readonly challenge: string;
  readonly redirectUri: string;
}

export class ScreenRoutes {
  readonly projects: ProjectDto[] = [];
  readonly exchanges: Array<Record<string, unknown>> = [];
  /** Codes the authorize page has issued, keyed by code. */
  readonly codes = new Map<string, Authorization>();
  ssoMode = "oidc";
  previewUrl = `${CONTENT_ORIGIN}/p/${PRISM_ID}/v/3?sig=abc&exp=1`;
  /** Extra chats `GET /v1/chats` returns regardless of the server's own incognito filter. */
  injectedChats: ChatSessionDto[] = [];
  deleteStatus = 204;
  /** Number of upcoming `POST .../messages` calls answered 503 before any stream opens. */
  failMessages = 0;
  readonly failedRunIds: string[] = [];

  constructor(readonly server: FakeRantaiServer) {}

  /** What the server's authorize page does: remember the challenge, mint a single-use code. */
  authorize(authorizeUrl: string, tag: string): string {
    const url = new URL(authorizeUrl);
    const code = `code_${tag}_0123456789abcdef`;
    this.codes.set(code, {
      challenge: url.searchParams.get("code_challenge") ?? "",
      redirectUri: url.searchParams.get("redirect_uri") ?? "",
    });
    const back = new URL(this.codes.get(code)?.redirectUri ?? "");
    back.searchParams.set("code", code);
    back.searchParams.set("state", url.searchParams.get("state") ?? "");
    return back.href;
  }

  private authed(request: Request): boolean {
    const token = request.headers.get("Authorization")?.replace(/^Bearer /, "") ?? "";
    return this.server.validAccess.has(token);
  }

  readonly fetch: FetchFn = async (request, init) => {
    const url = new URL(request.url);
    const path = url.pathname;
    const method = request.method;
    if (url.origin !== this.server.origin) return this.server.fetch(request, init);
    if (method === "POST" && path === "/v1/auth/sso/discover") {
      return json(200, { mode: this.ssoMode });
    }
    if (method === "POST" && path === "/v1/auth/mobile/token") return this.exchange(request);
    if (method === "POST" && path.endsWith("/messages") && this.failMessages > 0) {
      this.failMessages -= 1;
      this.failedRunIds.push(JSON.parse(await request.text()).runId);
      return json(503, { error: { code: "unavailable", message: "busy", requestId: "r" } });
    }
    const prism = path.startsWith("/v1/prisms/") || path.startsWith("/v1/projects/");
    const createProject = method === "POST" && path === "/v1/projects";
    if ((prism || createProject) && !this.authed(request)) {
      return json(401, { error: { code: "unauthenticated", message: "x", requestId: "r" } });
    }
    if (createProject) {
      const body = (await request.json()) as { name: string; description?: string };
      const project: ProjectDto = {
        id: `0193a000-0000-7000-8000-${String(this.projects.length + 1).padStart(12, "0")}`,
        name: body.name,
        description: body.description ?? "",
        instructions: "",
        createdAt: NOW,
        updatedAt: NOW,
      };
      this.projects.push(project);
      return json(201, project);
    }
    if (method === "DELETE" && path.startsWith("/v1/projects/")) {
      return new Response(null, { status: this.deleteStatus });
    }
    if (method === "GET" && path === `/v1/prisms/${PRISM_ID}`) {
      return json(200, {
        prism: { id: PRISM_ID, kind: "html", latestVersion: 3, title: "Q3", createdAt: NOW },
        versions: [],
      });
    }
    if (method === "POST" && path === `/v1/prisms/${PRISM_ID}/preview-url`) {
      return json(200, { previewUrl: this.previewUrl, expiresAtUnix: 2_000, cspPolicy: "x" });
    }
    if (method === "POST" && path === `/v1/prisms/${PRISM_ID}/public-links`) {
      return json(200, { token: "t", url: "https://cloud.rantai.id/share/t", version: 3 });
    }
    if (method === "GET" && path === "/v1/chats" && this.injectedChats.length > 0) {
      return json(200, { data: this.injectedChats, nextCursor: null });
    }
    return this.server.fetch(request, init);
  };

  private async exchange(request: Request): Promise<Response> {
    const body = (await request.json()) as Record<string, unknown>;
    this.exchanges.push(body);
    const code = typeof body.code === "string" ? body.code : "";
    const issued = this.codes.get(code);
    this.codes.delete(code);
    const verifier = typeof body.codeVerifier === "string" ? body.codeVerifier : "";
    if (
      issued === undefined ||
      issued.redirectUri !== body.redirectUri ||
      (await computeCodeChallenge(verifier)) !== issued.challenge
    ) {
      return json(401, {});
    }
    const pair = this.server.issue(code.slice(5, 12));
    return json(200, { ...pair, sessionId: SESSION_ID, expiresAt: "2099-01-01T00:00:00.000Z" });
  }
}

export class RecordingPushApi implements PushDeviceApi {
  readonly log: string[] = [];
  private next = 0;
  async register(input: { origin: ServerOrigin; sessionId: string; device: DevicePushToken }) {
    this.next += 1;
    this.log.push(`register ${input.origin} dev-${this.next}`);
    return { deviceId: `dev-${this.next}` };
  }
  async deactivate(input: { origin: ServerOrigin; deviceId: string }) {
    this.log.push(`deactivate ${input.origin} ${input.deviceId}`);
  }
}
