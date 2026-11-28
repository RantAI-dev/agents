//! Origin-keyed bearer session for the mobile transport.
//!
//! - Access token (`rsa_`, 15-minute TTL) lives in this object's memory only.
//! - Refresh token (`rsr_`) is the only value written to SecureStore, under a key derived from
//!   the normalized server origin, with `WHEN_UNLOCKED_THIS_DEVICE_ONLY`.
//! - `refreshOnce()` coalesces concurrent 401s onto one in-flight rotation; the server's 30-second
//!   grace window covers requests that were already in flight with the previous pair.

import { type ServerOrigin, normalizeServerOrigin, originStorageSuffix } from "./origin";

export const ACCESS_TOKEN_PREFIX = "rsa_";
export const REFRESH_TOKEN_PREFIX = "rsr_";
export const ACCESS_TOKEN_TTL_MS = 15 * 60 * 1000;
/** Refresh slightly early so a token never expires between the check and the request. */
export const ACCESS_TOKEN_EXPIRY_SKEW_MS = 30 * 1000;

export type KeychainAccessibility = "WHEN_UNLOCKED_THIS_DEVICE_ONLY";

export interface SecureStoreOptions {
  readonly keychainService: string;
  readonly keychainAccessible: KeychainAccessibility;
}

/** Bound to `expo-secure-store` (`getItemAsync` / `setItemAsync` / `deleteItemAsync`) at EAS build. */
export interface SecureStoreAdapter {
  getItem(key: string, options: SecureStoreOptions): Promise<string | null>;
  setItem(key: string, value: string, options: SecureStoreOptions): Promise<void>;
  deleteItem(key: string, options: SecureStoreOptions): Promise<void>;
}

export interface TokenPair {
  readonly accessToken: string;
  readonly refreshToken: string;
  /** Absolute expiry in epoch milliseconds; defaults to issue time + 15 minutes. */
  readonly accessExpiresAtMs?: number;
}

export type RefreshOutcome =
  | { readonly kind: "rotated"; readonly pair: TokenPair }
  /** Server answered 401 for the refresh token: family revoked or token reused. */
  | { readonly kind: "revoked" };

/** Calls `POST {origin}/v1/auth/mobile/token` with the refresh grant. Injected for testing. */
export type RefreshTransport = (
  origin: ServerOrigin,
  refreshToken: string,
) => Promise<RefreshOutcome>;

export interface SessionStoreConfig {
  readonly origin: string;
  readonly secureStore: SecureStoreAdapter;
  readonly refresh: RefreshTransport;
  readonly now?: () => number;
  /** Called after the stored family is wiped (revocation or sign-out), e.g. to route to login. */
  readonly onSignedOut?: (origin: ServerOrigin) => void;
}

export class TokenFormatError extends Error {
  override readonly name = "TokenFormatError";
}

export class SessionExpiredError extends Error {
  override readonly name = "SessionExpiredError";
}

const REFRESH_KEY_PREFIX = "rantai.session.refresh.";
const KEYCHAIN_SERVICE_PREFIX = "id.rantai.agents.session.";

function assertTokenPrefix(token: string, prefix: string, label: string): void {
  if (!token.startsWith(prefix) || token.length <= prefix.length) {
    throw new TokenFormatError(`${label} has the wrong token type`);
  }
}

export class OriginSessionStore {
  readonly origin: ServerOrigin;
  private readonly storageKey: string;
  private readonly storeOptions: SecureStoreOptions;
  private readonly secureStore: SecureStoreAdapter;
  private readonly transport: RefreshTransport;
  private readonly now: () => number;
  private readonly onSignedOut: ((origin: ServerOrigin) => void) | undefined;
  private access: { token: string; expiresAtMs: number } | null = null;
  private inflight: Promise<string> | null = null;
  /** Bumped by `signOut()` so a refresh that resolves afterwards cannot resurrect the session. */
  private epoch = 0;

  constructor(config: SessionStoreConfig) {
    this.origin = normalizeServerOrigin(config.origin);
    const suffix = originStorageSuffix(this.origin);
    this.storageKey = `${REFRESH_KEY_PREFIX}${suffix}`;
    this.storeOptions = Object.freeze({
      keychainService: `${KEYCHAIN_SERVICE_PREFIX}${suffix}`,
      keychainAccessible: "WHEN_UNLOCKED_THIS_DEVICE_ONLY",
    });
    this.secureStore = config.secureStore;
    this.transport = config.refresh;
    this.now = config.now ?? Date.now;
    this.onSignedOut = config.onSignedOut;
  }

  /** Persists a freshly exchanged pair (after PKCE code exchange or a rotation). */
  async setSession(pair: TokenPair): Promise<void> {
    assertTokenPrefix(pair.accessToken, ACCESS_TOKEN_PREFIX, "access token");
    assertTokenPrefix(pair.refreshToken, REFRESH_TOKEN_PREFIX, "refresh token");
    await this.secureStore.setItem(this.storageKey, pair.refreshToken, this.storeOptions);
    this.access = {
      token: pair.accessToken,
      expiresAtMs: pair.accessExpiresAtMs ?? this.now() + ACCESS_TOKEN_TTL_MS,
    };
  }

  /** In-memory access token if still fresh; never reads persistent storage. */
  peekAccessToken(): string | null {
    if (this.access === null) return null;
    if (this.now() >= this.access.expiresAtMs - ACCESS_TOKEN_EXPIRY_SKEW_MS) return null;
    return this.access.token;
  }

  /** Fresh access token, refreshing (single-flight) when RAM is empty or stale. */
  async getAccessToken(): Promise<string | null> {
    const cached = this.peekAccessToken();
    if (cached !== null) return cached;
    if (!(await this.hasStoredSession())) return null;
    try {
      return await this.refreshOnce();
    } catch (err) {
      if (err instanceof SessionExpiredError) return null;
      throw err;
    }
  }

  async hasStoredSession(): Promise<boolean> {
    return (await this.secureStore.getItem(this.storageKey, this.storeOptions)) !== null;
  }

  /**
   * Rotates the refresh token once for every caller currently waiting. Callers that observed a
   * 401 with access token `staleAccessToken` skip the network if another caller already rotated.
   */
  refreshOnce(staleAccessToken?: string): Promise<string> {
    if (this.inflight !== null) return this.inflight;
    const current = this.peekAccessToken();
    if (staleAccessToken !== undefined && current !== null && current !== staleAccessToken) {
      return Promise.resolve(current);
    }
    const epoch = this.epoch;
    const run = this.rotate(epoch).finally(() => {
      if (this.inflight === run) this.inflight = null;
    });
    this.inflight = run;
    return run;
  }

  /**
   * Drops the RAM access token and any in-flight refresh but keeps the stored refresh token, so
   * switching away from this server and back resumes without a fresh sign-in.
   */
  suspend(): void {
    this.epoch += 1;
    this.access = null;
    this.inflight = null;
  }

  /** Wipes RAM and SecureStore for this origin only. */
  async signOut(): Promise<void> {
    this.epoch += 1;
    this.access = null;
    this.inflight = null;
    await this.secureStore.deleteItem(this.storageKey, this.storeOptions);
    this.onSignedOut?.(this.origin);
  }

  private async rotate(epoch: number): Promise<string> {
    const refreshToken = await this.secureStore.getItem(this.storageKey, this.storeOptions);
    if (refreshToken === null) {
      this.access = null;
      throw new SessionExpiredError("no stored session for this server");
    }
    const outcome = await this.transport(this.origin, refreshToken);
    if (epoch !== this.epoch) {
      throw new SessionExpiredError("signed out during refresh");
    }
    if (outcome.kind === "revoked") {
      await this.signOut();
      throw new SessionExpiredError("session family revoked");
    }
    await this.setSession(outcome.pair);
    return outcome.pair.accessToken;
  }
}

/**
 * One store per normalized origin. Looking up Server B never returns, reads, or overwrites the
 * store (or SecureStore key) of Server A.
 */
export class SessionRegistry {
  private readonly stores = new Map<ServerOrigin, OriginSessionStore>();

  constructor(private readonly base: Omit<SessionStoreConfig, "origin">) {}

  forOrigin(origin: string): OriginSessionStore {
    const normalized = normalizeServerOrigin(origin);
    const existing = this.stores.get(normalized);
    if (existing !== undefined) return existing;
    const store = new OriginSessionStore({ ...this.base, origin: normalized });
    this.stores.set(normalized, store);
    return store;
  }
}

/**
 * Native fetch. `init` repeats `credentials: "omit"` because some runtimes (Bun) ignore the mode
 * on a constructed Request.
 */
export type FetchFn = (input: Request, init?: RequestInit) => Promise<Response>;

const OMIT_CREDENTIALS: RequestInit = Object.freeze({ credentials: "omit" });

/**
 * Wraps a transport so a 401 triggers one coalesced refresh and a single retry with the new
 * bearer token. Requests to any origin other than the store's never carry its token, and no
 * request carries cookies: on the bearer path the server ignores them anyway.
 */
export function withBearerRefresh(store: OriginSessionStore, fetchFn: FetchFn): FetchFn {
  return async (request) => {
    if (new URL(request.url).origin !== store.origin) {
      return fetchFn(await rebuild(request, null), OMIT_CREDENTIALS);
    }
    // bun's lib types `clone()` as undici's Request; the runtime object is the global Request.
    const retryCopy = request.clone() as Request;
    const token = await store.getAccessToken();
    const first = await fetchFn(await rebuild(request, token), OMIT_CREDENTIALS);
    if (first.status !== 401 || token === null) return first;
    let next: string;
    try {
      next = await store.refreshOnce(token);
    } catch (err) {
      if (err instanceof SessionExpiredError) return first;
      throw err;
    }
    return fetchFn(await rebuild(retryCopy, next), OMIT_CREDENTIALS);
  };
}

/**
 * Builds a new Request from parts. `new Request(req, { headers })` is not used because some
 * runtimes keep the original headers when the replacement set is empty.
 */
async function rebuild(request: Request, token: string | null): Promise<Request> {
  const headers = new Headers(request.headers);
  headers.delete("Authorization");
  headers.delete("Cookie");
  if (token !== null) headers.set("Authorization", `Bearer ${token}`);
  const hasBody = request.method !== "GET" && request.method !== "HEAD";
  return new Request(request.url, {
    method: request.method,
    headers,
    body: hasBody ? await request.arrayBuffer() : null,
    redirect: request.redirect,
    signal: request.signal,
    credentials: "omit",
  });
}
