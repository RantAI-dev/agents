//! `POST {origin}/v1/auth/refresh` transport for `OriginSessionStore`: the rotating `rsr_` token
//! travels in the JSON body only, never in a header, cookie, or query string.

import type { ServerOrigin } from "../session/origin";
import type { FetchFn, RefreshOutcome, RefreshTransport, TokenPair } from "../session/tokenStore";

export const REFRESH_PATH = "/v1/auth/refresh";

/** Refresh failed for a reason other than revocation (network, 5xx); the family stays stored. */
export class RefreshUnavailableError extends Error {
  override readonly name = "RefreshUnavailableError";
}

interface WireTokenPair {
  readonly accessToken?: unknown;
  readonly refreshToken?: unknown;
  readonly expiresAt?: unknown;
}

/** Wire `TokenPair` (refresh and mobile code exchange) to the store's shape; null if malformed. */
export function parseWireTokenPair(raw: unknown): TokenPair | null {
  const body = (typeof raw === "object" && raw !== null ? raw : {}) as WireTokenPair;
  if (typeof body.accessToken !== "string" || typeof body.refreshToken !== "string") return null;
  const expiresAtMs = typeof body.expiresAt === "string" ? Date.parse(body.expiresAt) : Number.NaN;
  return {
    accessToken: body.accessToken,
    refreshToken: body.refreshToken,
    ...(Number.isFinite(expiresAtMs) ? { accessExpiresAtMs: expiresAtMs } : {}),
  };
}

export function createRefreshTransport(fetchFn: FetchFn): RefreshTransport {
  return async (origin: ServerOrigin, refreshToken: string): Promise<RefreshOutcome> => {
    let res: Response;
    try {
      res = await fetchFn(
        new Request(`${origin}${REFRESH_PATH}`, {
          method: "POST",
          headers: { "Content-Type": "application/json", Accept: "application/json" },
          body: JSON.stringify({ refreshToken }),
          credentials: "omit",
          redirect: "error",
        }),
        { credentials: "omit" },
      );
    } catch {
      throw new RefreshUnavailableError("refresh request failed");
    }
    if (res.status === 401) return { kind: "revoked" };
    if (!res.ok) throw new RefreshUnavailableError(`refresh answered ${res.status}`);
    const pair = parseWireTokenPair(await res.json().catch(() => ({})));
    if (pair === null) {
      throw new RefreshUnavailableError("refresh response is missing the token pair");
    }
    return { kind: "rotated", pair };
  };
}
