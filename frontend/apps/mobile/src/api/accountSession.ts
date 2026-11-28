//! The single live account on the device. Switching server origin or signing out closes the
//! previous `MobileApi` first (aborting its streams and fencing late responses), drops its RAM
//! access token, and detaches its push device before the next account is usable.

import type { PushRegistry, RegistrationOutcome } from "../push/pushRegistry";
import { type ServerOrigin, normalizeServerOrigin } from "../session/origin";
import {
  type FetchFn,
  type SecureStoreAdapter,
  SessionRegistry,
  type TokenPair,
} from "../session/tokenStore";
import { MobileApi } from "./mobileApi";
import { createRefreshTransport } from "./refreshTransport";

export interface AccountSessionConfig {
  readonly secureStore: SecureStoreAdapter;
  readonly fetch: FetchFn;
  readonly push?: PushRegistry;
  readonly now?: () => number;
  /** A request stayed 401 after one refresh, or the refresh family was revoked. */
  readonly onAuthRequired?: (origin: ServerOrigin) => void;
}

export class NoActiveAccountError extends Error {
  override readonly name = "NoActiveAccountError";
}

export class AccountSession {
  readonly registry: SessionRegistry;
  private readonly config: AccountSessionConfig;
  private current: MobileApi | null = null;
  /** Revocation and the facade's final 401 both report; the UI hears about it once. */
  private authNotified = false;

  constructor(config: AccountSessionConfig) {
    this.config = config;
    this.registry = new SessionRegistry({
      secureStore: config.secureStore,
      refresh: createRefreshTransport(config.fetch),
      ...(config.now !== undefined ? { now: config.now } : {}),
      onSignedOut: (origin) => this.notifyAuthRequired(origin),
    });
  }

  /** The live facade, or null before the first `activate` / after `signOut`. */
  get api(): MobileApi | null {
    return this.current;
  }

  /**
   * Makes `origin` the live server. The old facade is closed synchronously, so nothing it was
   * doing can land after this returns; its push device is deactivated before resolving.
   */
  async activate(origin: string, pair?: TokenPair): Promise<MobileApi> {
    const normalized = normalizeServerOrigin(origin);
    const store = this.registry.forOrigin(normalized);
    const previous = this.current;
    previous?.close();
    const next = new MobileApi({
      store,
      fetch: this.config.fetch,
      onAuthRequired: (o) => this.notifyAuthRequired(o),
    });
    this.current = next;
    this.authNotified = false;
    if (previous !== null) await this.config.push?.signOut();
    if (pair !== undefined) await store.setSession(pair);
    return next;
  }

  /** Binds push to the live account's bearer session (`TokenPair.sessionId`). */
  registerPush(sessionId: string, isIncognito: boolean): Promise<RegistrationOutcome> {
    const api = this.requireApi();
    if (this.config.push === undefined) return Promise.resolve({ kind: "no_token" });
    return this.config.push.switchSession({ origin: api.origin, sessionId, isIncognito });
  }

  /** Signs out of the live server only: aborts streams, wipes its tokens, detaches push. */
  async signOut(): Promise<void> {
    const api = this.current;
    if (api === null) return;
    this.current = null;
    api.close();
    await this.config.push?.signOut();
    await this.registry.forOrigin(api.origin).signOut();
  }

  private notifyAuthRequired(origin: ServerOrigin): void {
    if (this.current?.origin !== origin || this.authNotified) return;
    this.authNotified = true;
    this.config.onAuthRequired?.(origin);
  }

  private requireApi(): MobileApi {
    if (this.current === null) throw new NoActiveAccountError("no server is active");
    return this.current;
  }
}
