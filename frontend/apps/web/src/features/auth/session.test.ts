import { describe, expect, test } from "bun:test";
import { NETWORK_ERROR_MESSAGE } from "@rantai/api-client";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { BAD_CREDENTIALS, discoverRoute, signInWithPassword } from "./session";

const LOGIN_OK = {
  userId: "0193b5c2-0000-7000-8000-0000000000a1",
  tenantId: "0193b5c2-0000-7000-8000-0000000000b1",
  displayName: "Shiro",
  sessionId: "0193b5c2-0000-7000-8000-0000000000c1",
};

describe("password sign-in", () => {
  test("posts email + password and returns the display name", async () => {
    const { api, seen } = mockApi(() => json(LOGIN_OK));
    expect(await signInWithPassword(api, " shiro@acme.co ", "pw")).toEqual({
      kind: "ok",
      displayName: "Shiro",
    });
    expect(seen).toHaveLength(1);
    expect(seen[0]?.method).toBe("POST");
    expect(seen[0]?.path).toBe("/v1/auth/login");
    expect(seen[0]?.body).toEqual({ email: "shiro@acme.co", password: "pw" });
  });

  test("401 shows a plain credentials message, not the server text", async () => {
    const { api } = mockApi(() => errorEnvelope(401, "unauthenticated", "Sign in or send a key."));
    expect(await signInWithPassword(api, "shiro@acme.co", "nope")).toEqual({
      kind: "error",
      message: BAD_CREDENTIALS,
    });
  });

  test("network failure resolves to an inline error instead of throwing", async () => {
    const { api } = mockApi(() => {
      throw new TypeError("Failed to fetch");
    });
    expect(await signInWithPassword(api, "shiro@acme.co", "pw")).toEqual({
      kind: "error",
      message: NETWORK_ERROR_MESSAGE,
    });
  });

  test("invalid input never reaches the server", async () => {
    const { api, seen } = mockApi(() => json(LOGIN_OK));
    expect((await signInWithPassword(api, "shiro", "")).kind).toBe("error");
    expect(seen).toHaveLength(0);
  });
});

describe("SSO discovery", () => {
  test("a verified OIDC route returns the domain and startPath", async () => {
    const { api, seen } = mockApi(() =>
      json({
        mode: "oidc",
        issuerUrl: "https://login.acme.co",
        clientId: "rantai",
        providerId: null,
        startPath: "/v1/auth/sso/start?domain=acme.co",
      }),
    );
    expect(await discoverRoute(api, "Dina@Acme.co")).toEqual({
      kind: "sso",
      domain: "acme.co",
      issuerUrl: "https://login.acme.co",
      startPath: "/v1/auth/sso/start?domain=acme.co",
    });
    expect(seen[0]?.path).toBe("/v1/auth/sso/discover");
    expect(seen[0]?.body).toEqual({ email: "dina@acme.co" });
  });

  test("bare domains are accepted for discovery while malformed input is rejected", async () => {
    const { api, seen } = mockApi(() => json({ mode: "password" }));
    expect(await discoverRoute(api, "dina@acme.co")).toEqual({ kind: "password" });
    expect(await discoverRoute(api, "acme.co")).toEqual({ kind: "password" });
    expect((await discoverRoute(api, "not-a-domain")).kind).toBe("error");
    expect(seen).toHaveLength(2);
  });
});
