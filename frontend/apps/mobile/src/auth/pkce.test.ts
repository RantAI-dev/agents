import { describe, expect, test } from "bun:test";
import {
  type AuthSessionAdapter,
  CUSTOM_SCHEME_REDIRECT_URI,
  type PendingAuthorization,
  PkceFlow,
  base64UrlEncode,
  beginAuthorization,
  computeCodeChallenge,
  generateCodeVerifier,
  parseAuthorizationCallback,
  runAuthorization,
} from "./pkce";

const CODE = "c0de_single_use_abcdef123456";

async function onPremPending(): Promise<PendingAuthorization> {
  return beginAuthorization({
    serverOrigin: "https://agents.company.corp",
    deployment: { kind: "onprem" },
  });
}

function callback(pending: PendingAuthorization, query: string): string {
  return `${pending.redirectUri}?${query}`;
}

describe("PKCE S256", () => {
  test("matches the RFC 7636 Appendix B test vector", async () => {
    expect(await computeCodeChallenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk")).toBe(
      "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM",
    );
  });

  test("verifier is 43 chars of unreserved alphabet from 32 random bytes", () => {
    const v = generateCodeVerifier();
    expect(v).toMatch(/^[A-Za-z0-9\-._~]{43}$/);
    expect(generateCodeVerifier()).not.toBe(v);
  });

  test("base64url has no padding", () => {
    expect(base64UrlEncode(new Uint8Array([0xfb, 0xff]))).toBe("-_8");
    expect(base64UrlEncode(new Uint8Array([0]))).toBe("AA");
  });

  test("rejects a short verifier", async () => {
    await expect(computeCodeChallenge("short")).rejects.toThrow();
  });
});

describe("authorize URL", () => {
  test("on-prem uses the reverse-domain custom scheme and S256", async () => {
    const pending = await onPremPending();
    const url = new URL(pending.authorizeUrl);
    expect(url.origin).toBe("https://agents.company.corp");
    expect(url.pathname).toBe("/v1/auth/mobile/authorize");
    expect(url.searchParams.get("code_challenge_method")).toBe("S256");
    expect(url.searchParams.get("code_challenge")).toBe(
      await computeCodeChallenge(pending.codeVerifier),
    );
    expect(url.searchParams.get("state")).toBe(pending.state);
    expect(url.searchParams.get("redirect_uri")).toBe(CUSTOM_SCHEME_REDIRECT_URI);
    // The verifier itself must never leave the device in the browser leg.
    expect(pending.authorizeUrl).not.toContain(pending.codeVerifier);
  });

  test("cloud uses the verified universal link", async () => {
    const pending = await beginAuthorization({
      serverOrigin: "https://cloud.rantai.id",
      deployment: { kind: "cloud", universalLinkRedirect: "https://cloud.rantai.id/m/callback" },
    });
    expect(pending.redirectUri).toBe("https://cloud.rantai.id/m/callback");
    expect(new URL(pending.authorizeUrl).searchParams.get("redirect_uri")).toBe(
      "https://cloud.rantai.id/m/callback",
    );
  });

  test("cloud refuses a non-https universal link", async () => {
    await expect(
      beginAuthorization({
        serverOrigin: "https://cloud.rantai.id",
        deployment: { kind: "cloud", universalLinkRedirect: "http://cloud.rantai.id/cb" },
      }),
    ).rejects.toThrow();
  });
});

describe("callback parsing", () => {
  test("accepts a valid single-use code", async () => {
    const pending = await onPremPending();
    const flow = new PkceFlow(pending);
    const result = flow.acceptCallback(callback(pending, `code=${CODE}&state=${pending.state}`));
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.exchange.url).toBe("https://agents.company.corp/v1/auth/mobile/token");
    expect(result.exchange.body).toEqual({
      grantType: "authorization_code",
      code: CODE,
      codeVerifier: pending.codeVerifier,
      redirectUri: CUSTOM_SCHEME_REDIRECT_URI,
    });
    // Replaying the same callback is refused.
    expect(flow.acceptCallback(callback(pending, `code=${CODE}&state=${pending.state}`))).toEqual({
      ok: false,
      reason: "already_consumed",
    });
  });

  test("rejects wrong state", async () => {
    const pending = await onPremPending();
    expect(
      parseAuthorizationCallback(callback(pending, `code=${CODE}&state=attacker`), pending),
    ).toEqual({ ok: false, reason: "state_mismatch" });
    expect(parseAuthorizationCallback(callback(pending, `code=${CODE}`), pending)).toEqual({
      ok: false,
      reason: "state_mismatch",
    });
  });

  test("a forged callback burns the attempt so a later real one cannot be injected", async () => {
    const pending = await onPremPending();
    const flow = new PkceFlow(pending);
    expect(flow.acceptCallback(callback(pending, `code=${CODE}&state=nope`)).ok).toBe(false);
    expect(flow.acceptCallback(callback(pending, `code=${CODE}&state=${pending.state}`))).toEqual({
      ok: false,
      reason: "already_consumed",
    });
  });

  test.each([
    "access_token=rsa_leak&state=STATE",
    "code=CODE&state=STATE&access_token=rsa_leak",
    "refresh_token=rsr_leak&state=STATE",
    "id_token=eyJ&state=STATE",
  ])("rejects raw tokens in the query (%s)", async (query) => {
    const pending = await onPremPending();
    const url = callback(pending, query.replace("STATE", pending.state).replace("CODE", CODE));
    expect(parseAuthorizationCallback(url, pending)).toEqual({
      ok: false,
      reason: "token_in_redirect",
    });
  });

  test("rejects raw access_token in the fragment (implicit flow)", async () => {
    const pending = await onPremPending();
    const url = `${pending.redirectUri}#access_token=rsa_leak&state=${pending.state}`;
    expect(parseAuthorizationCallback(url, pending)).toEqual({
      ok: false,
      reason: "token_in_redirect",
    });
  });

  test("rejects callbacks to a different redirect target", async () => {
    const pending = await onPremPending();
    for (const url of [
      `evil.app://callback?code=${CODE}&state=${pending.state}`,
      `id.rantai.agents://other?code=${CODE}&state=${pending.state}`,
      `https://evil.com/callback?code=${CODE}&state=${pending.state}`,
    ]) {
      expect(parseAuthorizationCallback(url, pending)).toEqual({
        ok: false,
        reason: "redirect_mismatch",
      });
    }
  });

  test("rejects duplicate, missing, or malformed codes and surfaces errors", async () => {
    const pending = await onPremPending();
    const s = pending.state;
    expect(
      parseAuthorizationCallback(callback(pending, `code=a&code=b&state=${s}`), pending),
    ).toEqual({ ok: false, reason: "duplicate_param" });
    expect(parseAuthorizationCallback(callback(pending, `state=${s}`), pending)).toEqual({
      ok: false,
      reason: "missing_code",
    });
    expect(
      parseAuthorizationCallback(callback(pending, `code=%3Cx%3E&state=${s}`), pending),
    ).toEqual({ ok: false, reason: "missing_code" });
    expect(
      parseAuthorizationCallback(callback(pending, `error=access_denied&state=${s}`), pending),
    ).toEqual({ ok: false, reason: "authorization_denied" });
  });

  test("runAuthorization drives the adapter and returns the exchange", async () => {
    const adapter: AuthSessionAdapter = {
      openAuthSession: async (authorizeUrl, redirectUri) => {
        const state = new URL(authorizeUrl).searchParams.get("state") ?? "";
        return `${redirectUri}?code=${CODE}&state=${state}`;
      },
    };
    const result = await runAuthorization(adapter, {
      serverOrigin: "https://agents.company.corp",
      deployment: { kind: "onprem" },
    });
    expect(result?.ok).toBe(true);

    const dismissed = await runAuthorization(
      { openAuthSession: async () => null },
      { serverOrigin: "https://agents.company.corp", deployment: { kind: "onprem" } },
    );
    expect(dismissed).toBeNull();
  });
});
