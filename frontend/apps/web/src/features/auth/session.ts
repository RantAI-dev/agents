import { ApiRequestError, NETWORK_ERROR_MESSAGE } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";
import { isLikelyEmail, ssoDomainFrom } from "./sso";

export type SignInOutcome =
  | { kind: "ok"; displayName: string }
  | { kind: "error"; message: string };

export const BAD_CREDENTIALS = "That email and password don't match. Try again.";

/** Password sign-in; the server sets the `__Host-` session cookie on success. */
export async function signInWithPassword(
  api: RantaiApi,
  email: string,
  password: string,
): Promise<SignInOutcome> {
  if (!isLikelyEmail(email) || password.length === 0) {
    return { kind: "error", message: "Enter your email and password." };
  }
  try {
    const res = await api.login({ email: email.trim(), password });
    return { kind: "ok", displayName: res.displayName };
  } catch (err) {
    if (err instanceof ApiRequestError && err.status === 401) {
      return { kind: "error", message: BAD_CREDENTIALS };
    }
    if (err instanceof ApiRequestError && !err.isNetwork) {
      return { kind: "error", message: err.message };
    }
    return { kind: "error", message: NETWORK_ERROR_MESSAGE };
  }
}

export type SsoRoute =
  | { kind: "sso"; domain: string; issuerUrl: string | null; startPath: string | null }
  | { kind: "password" }
  | { kind: "error"; message: string };

const SSO_MODES = new Set(["oidc"]);

/** Asks the server whether this work email or bare company domain signs in through an IdP. */
export async function discoverRoute(api: RantaiApi, input: string): Promise<SsoRoute> {
  const parsed = ssoDomainFrom(input);
  if (parsed.kind === "invalid") {
    return {
      kind: "error",
      message: parsed.message,
    };
  }
  const value = input.trim().toLowerCase();
  try {
    const res = await api.discoverSso(value);
    if (!SSO_MODES.has(res.mode)) return { kind: "password" };
    return {
      kind: "sso",
      domain: parsed.domain,
      issuerUrl: res.issuerUrl ?? null,
      startPath:
        typeof res.startPath === "string" && res.startPath.startsWith("/") ? res.startPath : null,
    };
  } catch {
    return { kind: "error", message: NETWORK_ERROR_MESSAGE };
  }
}
