//! `POST {origin}/v1/auth/mobile/token`: trades the single-use PKCE `code` + `code_verifier` for a
//! bearer pair. The body carries only the contract's `MobileTokenExchangeRequest` fields.

import type { TokenExchangeRequest } from "../auth/pkce";
import type { FetchFn, TokenPair } from "../session/tokenStore";
import { parseWireTokenPair } from "./refreshTransport";

export interface ExchangedSession {
  readonly pair: TokenPair;
  /** Bearer session id; push devices are bound to it. */
  readonly sessionId: string;
}

export type TokenExchangeFailure = "code_rejected" | "unavailable" | "malformed_response";

export class TokenExchangeError extends Error {
  override readonly name = "TokenExchangeError";
  constructor(readonly reason: TokenExchangeFailure) {
    super(`token exchange failed: ${reason}`);
  }
}

export async function exchangeAuthorizationCode(
  fetchFn: FetchFn,
  exchange: TokenExchangeRequest,
): Promise<ExchangedSession> {
  const { code, codeVerifier, redirectUri } = exchange.body;
  let res: Response;
  try {
    res = await fetchFn(
      new Request(exchange.url, {
        method: "POST",
        headers: { "Content-Type": "application/json", Accept: "application/json" },
        body: JSON.stringify({ code, codeVerifier, redirectUri }),
        credentials: "omit",
        redirect: "error",
      }),
      { credentials: "omit" },
    );
  } catch {
    throw new TokenExchangeError("unavailable");
  }
  if (res.status === 401 || res.status === 400) throw new TokenExchangeError("code_rejected");
  if (!res.ok) throw new TokenExchangeError("unavailable");
  const raw: unknown = await res.json().catch(() => null);
  const pair = parseWireTokenPair(raw);
  const sessionId =
    typeof raw === "object" && raw !== null ? (raw as { sessionId?: unknown }).sessionId : null;
  if (pair === null || typeof sessionId !== "string" || sessionId === "") {
    throw new TokenExchangeError("malformed_response");
  }
  return { pair, sessionId };
}
