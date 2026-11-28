//! Login screen: choose Cloud or an On-Premise server, discover how that tenant signs in, then
//! sign in through the system browser with PKCE and store the bearer pair for that origin only.
//!
//! Credentials are never typed into the app. Password tenants use the same browser flow (the
//! server's own page collects the password), because `/v1/auth/login` issues a cookie session and
//! mobile transport is bearer-only. Switching server mid-flow burns the pending authorization, so
//! a callback minted for the old server can never sign the user into the new one.

import { createRantaiApi } from "@rantai/api-client";
import type { AccountSession } from "../api/accountSession";
import {
  TokenExchangeError,
  type TokenExchangeFailure,
  exchangeAuthorizationCode,
} from "../api/tokenExchange";
import {
  type AuthSessionAdapter,
  type CallbackRejection,
  type Deployment,
  PkceFlow,
  type RandomBytes,
  type Sha256,
  beginAuthorization,
} from "../auth/pkce";
import { InvalidOriginError, type ServerOrigin, normalizeServerOrigin } from "../session/origin";
import type { FetchFn } from "../session/tokenStore";
import { Observable } from "./observable";

export type ServerKind = "cloud" | "onprem";

export interface ServerChoice {
  readonly kind: ServerKind;
  readonly origin: ServerOrigin;
}

export type SignInMode = "password" | "oidc" | "saml";

export type LoginStep =
  | "choose_server"
  | "enter_email"
  | "awaiting_browser"
  | "exchanging"
  | "signed_in";

export type LoginError =
  | "invalid_origin"
  | "invalid_email"
  | "discovery_failed"
  | "browser_dismissed"
  | "no_pending_sign_in"
  | "activation_failed"
  | CallbackRejection
  | TokenExchangeFailure;

export interface SignedInSession {
  readonly origin: ServerOrigin;
  readonly sessionId: string;
}

export interface LoginState {
  readonly step: LoginStep;
  readonly server: ServerChoice | null;
  readonly email: string;
  readonly signInMode: SignInMode | null;
  readonly error: LoginError | null;
  readonly session: SignedInSession | null;
}

export interface CloudServerConfig {
  readonly origin: string;
  /** Verified Universal Link redirect, e.g. `appConfig.extra.universalLinkRedirect`. */
  readonly universalLinkRedirect: string;
}

export interface LoginControllerConfig {
  readonly account: AccountSession;
  readonly fetch: FetchFn;
  readonly browser: AuthSessionAdapter;
  readonly cloud: CloudServerConfig;
  readonly random?: RandomBytes;
  readonly sha256?: Sha256;
  readonly onSignedIn?: (session: SignedInSession) => void;
}

const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;

export const INITIAL_LOGIN_STATE: LoginState = Object.freeze({
  step: "choose_server",
  server: null,
  email: "",
  signInMode: null,
  error: null,
  session: null,
});

function toSignInMode(mode: string): SignInMode {
  return mode === "oidc" || mode === "saml" ? mode : "password";
}

export class LoginScreenController extends Observable<LoginState> {
  private flow: PkceFlow | null = null;
  /** Bumped on every server change so late browser or network results are dropped. */
  private generation = 0;

  constructor(private readonly config: LoginControllerConfig) {
    super(INITIAL_LOGIN_STATE);
  }

  get hasPendingAuthorization(): boolean {
    return this.flow !== null;
  }

  selectCloud(): void {
    this.choose({ kind: "cloud", origin: normalizeServerOrigin(this.config.cloud.origin) });
  }

  /** Returns false (and sets `invalid_origin`) for anything but a bare https origin. */
  selectOnPrem(input: string): boolean {
    try {
      this.choose({ kind: "onprem", origin: normalizeServerOrigin(input) });
      return true;
    } catch (err) {
      if (!(err instanceof InvalidOriginError)) throw err;
      this.patch({ error: "invalid_origin" });
      return false;
    }
  }

  backToServerChoice(): void {
    this.burn();
    this.set(INITIAL_LOGIN_STATE);
  }

  /** `POST /v1/auth/sso/discover` on the chosen server; unauthenticated and cookie-free. */
  async discover(email: string): Promise<SignInMode | null> {
    const server = this.state.server;
    const trimmed = email.trim();
    if (server === null) return null;
    if (!EMAIL_RE.test(trimmed)) {
      this.patch({ email: trimmed, error: "invalid_email" });
      return null;
    }
    const generation = this.generation;
    this.patch({ email: trimmed, error: null });
    const api = createRantaiApi({
      baseUrl: server.origin,
      includeCredentials: false,
      fetch: (input, init) => {
        const request =
          input instanceof Request
            ? input
            : new Request(typeof input === "string" ? input : input.href, init);
        return this.config.fetch(request, init);
      },
    });
    try {
      const response = await api.discoverSso(trimmed);
      if (generation !== this.generation) return null;
      const mode = toSignInMode(response.mode);
      this.patch({ signInMode: mode });
      return mode;
    } catch {
      if (generation === this.generation) this.patch({ error: "discovery_failed" });
      return null;
    }
  }

  /** Opens the system browser; resolves true once the account is active. */
  async signIn(): Promise<boolean> {
    const server = this.state.server;
    if (server === null) return false;
    this.burn();
    const generation = this.generation;
    const pending = await beginAuthorization({
      serverOrigin: server.origin,
      deployment: this.deployment(server.kind),
      ...(this.config.random !== undefined ? { random: this.config.random } : {}),
      ...(this.config.sha256 !== undefined ? { sha256: this.config.sha256 } : {}),
    });
    if (generation !== this.generation) return false;
    const flow = new PkceFlow(pending);
    this.flow = flow;
    this.patch({ step: "awaiting_browser", error: null });
    const callback = await this.config.browser.openAuthSession(
      pending.authorizeUrl,
      pending.redirectUri,
    );
    if (generation !== this.generation || this.flow !== flow)
      return this.state.step === "signed_in";
    if (callback === null) {
      this.burn();
      this.patch({ step: "enter_email", error: "browser_dismissed" });
      return false;
    }
    return this.handleCallback(callback);
  }

  /** Callback delivered by the OS as a deep link (or by the browser sheet). */
  async handleCallback(url: string): Promise<boolean> {
    const flow = this.flow;
    if (flow === null) {
      // The browser sheet and the OS can both deliver the same callback; the second is moot.
      if (this.state.step === "exchanging" || this.state.step === "signed_in") return false;
      this.patch({ error: "no_pending_sign_in" });
      return false;
    }
    const accepted = flow.acceptCallback(url);
    if (!accepted.ok) {
      if (accepted.reason !== "redirect_mismatch") this.burn();
      this.patch({ step: "enter_email", error: accepted.reason });
      return false;
    }
    this.flow = null;
    const generation = this.generation;
    this.patch({ step: "exchanging", error: null });
    try {
      const exchanged = await exchangeAuthorizationCode(this.config.fetch, accepted.exchange);
      if (generation !== this.generation) return false;
      await this.config.account.activate(flow.pending.origin, exchanged.pair);
      if (generation !== this.generation) return false;
      const session = Object.freeze({
        origin: flow.pending.origin,
        sessionId: exchanged.sessionId,
      });
      this.patch({ step: "signed_in", session });
      this.config.onSignedIn?.(session);
      return true;
    } catch (err) {
      if (generation !== this.generation) return false;
      const error = err instanceof TokenExchangeError ? err.reason : "activation_failed";
      this.patch({ step: "enter_email", error });
      return false;
    }
  }

  private choose(server: ServerChoice): void {
    this.burn();
    this.set({ ...INITIAL_LOGIN_STATE, step: "enter_email", server });
  }

  private burn(): void {
    this.generation += 1;
    this.flow = null;
  }

  private deployment(kind: ServerKind): Deployment {
    if (kind === "onprem") return { kind: "onprem" };
    return { kind: "cloud", universalLinkRedirect: this.config.cloud.universalLinkRedirect };
  }
}
