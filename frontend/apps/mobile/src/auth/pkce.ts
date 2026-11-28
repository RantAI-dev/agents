//! Mobile OAuth sign-in with PKCE S256 (RFC 7636) through the system browser (RFC 8252).
//!
//! The server redirects back with a 60-second single-use `code` bound to the challenge; tokens are
//! only ever obtained by exchanging `code + code_verifier` at `/v1/auth/mobile/token`. A callback
//! that carries any token directly is treated as an attack and rejected.

import { type ServerOrigin, normalizeServerOrigin } from "../session/origin";

export const CUSTOM_SCHEME_REDIRECT_URI = "id.rantai.agents://callback";
export const AUTHORIZE_PATH = "/v1/auth/mobile/authorize";
export const TOKEN_PATH = "/v1/auth/mobile/token";

const VERIFIER_BYTES = 32;
const STATE_BYTES = 32;
const VERIFIER_RE = /^[A-Za-z0-9\-._~]{43,128}$/;
const CODE_RE = /^[A-Za-z0-9\-._~]{16,512}$/;
const TOKEN_PARAMS = ["access_token", "refresh_token", "id_token", "token", "accessToken"];

export type RandomBytes = (length: number) => Uint8Array;
export type Sha256 = (data: Uint8Array<ArrayBuffer>) => Promise<Uint8Array>;

/** Bound to `expo-auth-session` / `expo-web-browser` (`openAuthSessionAsync`) at EAS build. */
export interface AuthSessionAdapter {
  /** Opens the system browser and resolves with the callback URL, or null if dismissed. */
  openAuthSession(authorizeUrl: string, redirectUri: string): Promise<string | null>;
}

export const defaultRandomBytes: RandomBytes = (length) =>
  crypto.getRandomValues(new Uint8Array(length));

export const defaultSha256: Sha256 = async (data) =>
  new Uint8Array(await crypto.subtle.digest("SHA-256", data));

export function base64UrlEncode(bytes: Uint8Array): string {
  const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  let out = "";
  let i = 0;
  for (; i + 2 < bytes.length; i += 3) {
    const n = ((bytes[i] ?? 0) << 16) | ((bytes[i + 1] ?? 0) << 8) | (bytes[i + 2] ?? 0);
    out += `${alphabet.charAt(n >> 18)}${alphabet.charAt((n >> 12) & 63)}`;
    out += `${alphabet.charAt((n >> 6) & 63)}${alphabet.charAt(n & 63)}`;
  }
  const rest = bytes.length - i;
  if (rest === 1) {
    const n = (bytes[i] ?? 0) << 16;
    out += `${alphabet.charAt(n >> 18)}${alphabet.charAt((n >> 12) & 63)}`;
  } else if (rest === 2) {
    const n = ((bytes[i] ?? 0) << 16) | ((bytes[i + 1] ?? 0) << 8);
    out += `${alphabet.charAt(n >> 18)}${alphabet.charAt((n >> 12) & 63)}`;
    out += alphabet.charAt((n >> 6) & 63);
  }
  return out;
}

export function generateCodeVerifier(random: RandomBytes = defaultRandomBytes): string {
  const bytes = random(VERIFIER_BYTES);
  if (bytes.length !== VERIFIER_BYTES) throw new Error("random source returned too few bytes");
  return base64UrlEncode(bytes);
}

export async function computeCodeChallenge(
  verifier: string,
  sha256: Sha256 = defaultSha256,
): Promise<string> {
  if (!VERIFIER_RE.test(verifier)) throw new Error("code verifier violates RFC 7636 §4.1");
  return base64UrlEncode(await sha256(new TextEncoder().encode(verifier)));
}

export type Deployment =
  /** Verified Universal Link (iOS AASA) / App Link (Android assetlinks.json) on the Cloud host. */
  | { readonly kind: "cloud"; readonly universalLinkRedirect: string }
  /** Reverse-domain private-use scheme (RFC 8252 §7.1); PKCE is mandatory, never optional. */
  | { readonly kind: "onprem" };

export function resolveRedirectUri(deployment: Deployment): string {
  if (deployment.kind === "onprem") return CUSTOM_SCHEME_REDIRECT_URI;
  const url = new URL(deployment.universalLinkRedirect);
  if (url.protocol !== "https:" || url.search !== "" || url.hash !== "" || url.username !== "") {
    throw new Error("universal link redirect must be a bare https URL");
  }
  return url.href;
}

export interface PendingAuthorization {
  readonly origin: ServerOrigin;
  readonly redirectUri: string;
  readonly state: string;
  readonly codeVerifier: string;
  readonly authorizeUrl: string;
}

export interface BeginAuthorizationInput {
  readonly serverOrigin: string;
  readonly deployment: Deployment;
  readonly random?: RandomBytes;
  readonly sha256?: Sha256;
}

export function buildAuthorizeUrl(
  origin: ServerOrigin,
  params: { codeChallenge: string; state: string; redirectUri: string },
): string {
  const url = new URL(AUTHORIZE_PATH, origin);
  url.searchParams.set("code_challenge", params.codeChallenge);
  url.searchParams.set("code_challenge_method", "S256");
  url.searchParams.set("state", params.state);
  url.searchParams.set("redirect_uri", params.redirectUri);
  url.searchParams.set("response_type", "code");
  return url.href;
}

export async function beginAuthorization(
  input: BeginAuthorizationInput,
): Promise<PendingAuthorization> {
  const origin = normalizeServerOrigin(input.serverOrigin);
  const random = input.random ?? defaultRandomBytes;
  const codeVerifier = generateCodeVerifier(random);
  const codeChallenge = await computeCodeChallenge(codeVerifier, input.sha256);
  const state = base64UrlEncode(random(STATE_BYTES));
  const redirectUri = resolveRedirectUri(input.deployment);
  return Object.freeze({
    origin,
    redirectUri,
    state,
    codeVerifier,
    authorizeUrl: buildAuthorizeUrl(origin, { codeChallenge, state, redirectUri }),
  });
}

export type CallbackRejection =
  | "malformed_url"
  | "redirect_mismatch"
  | "token_in_redirect"
  | "duplicate_param"
  | "authorization_denied"
  | "state_mismatch"
  | "missing_code"
  | "already_consumed";

export type CallbackResult =
  | { readonly ok: true; readonly code: string }
  | { readonly ok: false; readonly reason: CallbackRejection };

function timingSafeEqual(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

function sameRedirectTarget(actual: URL, expected: URL): boolean {
  return (
    actual.protocol === expected.protocol &&
    actual.host === expected.host &&
    (actual.pathname || "/") === (expected.pathname || "/")
  );
}

/** Stateless validation of one callback URL against its pending authorization. */
export function parseAuthorizationCallback(
  callbackUrl: string,
  pending: Pick<PendingAuthorization, "redirectUri" | "state">,
): CallbackResult {
  let url: URL;
  try {
    url = new URL(callbackUrl);
  } catch {
    return { ok: false, reason: "malformed_url" };
  }
  if (!sameRedirectTarget(url, new URL(pending.redirectUri))) {
    return { ok: false, reason: "redirect_mismatch" };
  }
  const fragment = new URLSearchParams(url.hash.startsWith("#") ? url.hash.slice(1) : url.hash);
  for (const name of TOKEN_PARAMS) {
    if (url.searchParams.has(name) || fragment.has(name)) {
      return { ok: false, reason: "token_in_redirect" };
    }
  }
  if (url.hash !== "") return { ok: false, reason: "malformed_url" };
  for (const name of ["state", "code", "error"]) {
    if (url.searchParams.getAll(name).length > 1) return { ok: false, reason: "duplicate_param" };
  }
  const state = url.searchParams.get("state");
  if (state === null || !timingSafeEqual(state, pending.state)) {
    return { ok: false, reason: "state_mismatch" };
  }
  if (url.searchParams.has("error")) return { ok: false, reason: "authorization_denied" };
  const code = url.searchParams.get("code");
  if (code === null || !CODE_RE.test(code)) return { ok: false, reason: "missing_code" };
  return { ok: true, code };
}

export interface TokenExchangeRequest {
  readonly url: string;
  readonly body: {
    readonly grantType: "authorization_code";
    readonly code: string;
    readonly codeVerifier: string;
    readonly redirectUri: string;
  };
}

/**
 * Holds one pending authorization and hands out its code exactly once. Any later callback,
 * including a replay of the accepted one, is rejected so a code can never be exchanged twice.
 */
export class PkceFlow {
  private consumed = false;

  constructor(readonly pending: PendingAuthorization) {}

  acceptCallback(
    callbackUrl: string,
  ): { ok: true; exchange: TokenExchangeRequest } | { ok: false; reason: CallbackRejection } {
    if (this.consumed) return { ok: false, reason: "already_consumed" };
    const result = parseAuthorizationCallback(callbackUrl, this.pending);
    if (!result.ok) {
      // Fail closed: a forged or mismatched callback burns the attempt.
      if (result.reason !== "redirect_mismatch") this.consumed = true;
      return result;
    }
    this.consumed = true;
    return {
      ok: true,
      exchange: {
        url: new URL(TOKEN_PATH, this.pending.origin).href,
        body: {
          grantType: "authorization_code",
          code: result.code,
          codeVerifier: this.pending.codeVerifier,
          redirectUri: this.pending.redirectUri,
        },
      },
    };
  }
}

/** Runs the system-browser leg; returns null when the user dismisses the sheet. */
export async function runAuthorization(
  adapter: AuthSessionAdapter,
  input: BeginAuthorizationInput,
): Promise<
  { ok: true; exchange: TokenExchangeRequest } | { ok: false; reason: CallbackRejection } | null
> {
  const flow = new PkceFlow(await beginAuthorization(input));
  const callback = await adapter.openAuthSession(
    flow.pending.authorizeUrl,
    flow.pending.redirectUri,
  );
  if (callback === null) return null;
  return flow.acceptCallback(callback);
}
