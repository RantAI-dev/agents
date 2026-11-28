//! Projects, Prism viewer, and Settings controllers.

import type { ProjectDto } from "@rantai/api-client";
import type { AccountSession } from "../api/accountSession";
import { StaleSessionError } from "../api/mobileApi";
import {
  type BillingVisibility,
  type Edition,
  type MobilePlatform,
  billingVisibility,
  canOpenPurchaseTarget,
} from "../billing/iapCompliance";
import {
  type HardenedWebViewProps,
  InvalidContentOriginError,
  type WebViewNavigationRequest,
  hardenedWebViewProps,
} from "../prism/webviewGuard";
import type { PushRegistry, RegistrationOutcome } from "../push/pushRegistry";
import type { TokenPair } from "../session/tokenStore";
import { type ColorScheme, type ColorTokens, colors, fonts, radius } from "../theme/tokens";
import { type ApiSource, type LoadStatus, requireApi } from "./chatScreens";
import type { Navigator } from "./navigation";
import { type AccountScoped, Observable } from "./observable";

export interface ProjectsState {
  readonly status: LoadStatus;
  readonly items: readonly ProjectDto[];
  readonly error: unknown;
}

export class InvalidProjectNameError extends Error {
  override readonly name = "InvalidProjectNameError";
}

const MAX_PROJECT_NAME = 120;
const EMPTY_PROJECTS: ProjectsState = Object.freeze({
  status: "idle",
  items: Object.freeze([]),
  error: null,
});

export class ProjectsScreenController extends Observable<ProjectsState> implements AccountScoped {
  private generation = 0;

  constructor(private readonly source: ApiSource) {
    super(EMPTY_PROJECTS);
  }

  async load(): Promise<void> {
    const generation = this.generation;
    this.patch({ status: this.state.items.length > 0 ? "refreshing" : "loading", error: null });
    try {
      const page = await requireApi(this.source).listProjects();
      if (generation === this.generation) {
        this.set({ status: "ready", items: page.data, error: null });
      }
    } catch (err) {
      if (generation === this.generation && !(err instanceof StaleSessionError)) {
        this.patch({ status: "error", error: err });
      }
    }
  }

  async create(name: string, description?: string): Promise<ProjectDto> {
    const trimmed = name.trim();
    if (trimmed === "" || trimmed.length > MAX_PROJECT_NAME) {
      throw new InvalidProjectNameError(`project name must be 1–${MAX_PROJECT_NAME} characters`);
    }
    const generation = this.generation;
    const project = await requireApi(this.source).createProject({
      name: trimmed,
      ...(description !== undefined && description.trim() !== ""
        ? { description: description.trim() }
        : {}),
    });
    if (generation === this.generation) this.patch({ items: [project, ...this.state.items] });
    return project;
  }

  /** Optimistic delete; the row comes back if the server refuses. */
  async remove(projectId: string): Promise<void> {
    const generation = this.generation;
    const before = this.state.items;
    this.patch({ items: before.filter((p) => p.id !== projectId) });
    try {
      await requireApi(this.source).deleteProject(projectId);
    } catch (err) {
      if (generation === this.generation) this.patch({ items: before, error: err });
      throw err;
    }
  }

  reset(): void {
    this.generation += 1;
    this.set(EMPTY_PROJECTS);
  }
}

/** Bound to `expo-clipboard` `setStringAsync`. */
export interface ClipboardAdapter {
  setString(value: string): Promise<void>;
}

export type PrismStatus = "idle" | "loading" | "ready" | "blocked" | "error";

export interface PrismViewerState {
  readonly status: PrismStatus;
  readonly prismId: string | null;
  readonly title: string | null;
  /** Only ever set to props whose initial URL passed the content-origin guard. */
  readonly webView: HardenedWebViewProps | null;
  readonly expiresAtMs: number | null;
  readonly shareUrl: string | null;
  readonly error: unknown;
}

export interface PrismViewerConfig {
  readonly source: ApiSource;
  /** The separate Prism content origin (never the API origin). */
  readonly contentOrigin: string;
  readonly clipboard?: ClipboardAdapter;
  readonly previewTtlSeconds?: number;
  readonly now?: () => number;
}

const EMPTY_PRISM: PrismViewerState = Object.freeze({
  status: "idle",
  prismId: null,
  title: null,
  webView: null,
  expiresAtMs: null,
  shareUrl: null,
  error: null,
});

export class PrismViewerController extends Observable<PrismViewerState> implements AccountScoped {
  private generation = 0;

  constructor(private readonly config: PrismViewerConfig) {
    super(EMPTY_PRISM);
  }

  /** Resolves a signed preview URL (latest version unless given) and arms the WebView guard. */
  async open(prismId: string, version?: number): Promise<PrismStatus> {
    this.generation += 1;
    const generation = this.generation;
    this.set({ ...EMPTY_PRISM, status: "loading", prismId });
    try {
      const api = requireApi(this.config.source);
      const detail = await api.getPrism(prismId);
      const preview = await api.createPrismPreviewUrl(prismId, {
        version: version ?? detail.prism.latestVersion,
        ...(this.config.previewTtlSeconds !== undefined
          ? { ttlSeconds: this.config.previewTtlSeconds }
          : {}),
      });
      if (generation !== this.generation) return this.state.status;
      const webView = hardenedWebViewProps(preview.previewUrl, this.config.contentOrigin);
      this.patch({
        status: "ready",
        title: detail.prism.title,
        webView,
        expiresAtMs: preview.expiresAtUnix * 1000,
      });
    } catch (err) {
      if (generation !== this.generation || err instanceof StaleSessionError) {
        return this.state.status;
      }
      const blocked = err instanceof InvalidContentOriginError;
      this.patch({ status: blocked ? "blocked" : "error", webView: null, error: err });
    }
    return this.state.status;
  }

  /** `onShouldStartLoadWithRequest`; blocks everything while no guarded preview is loaded. */
  shouldStartLoad(request: WebViewNavigationRequest): boolean {
    const webView = this.state.webView;
    return webView?.onShouldStartLoadWithRequest(request) === true;
  }

  /** Signed URLs live ≤5 minutes; re-`open` when this turns true before reloading. */
  isPreviewExpired(): boolean {
    const expires = this.state.expiresAtMs;
    return expires === null || (this.config.now ?? Date.now)() >= expires;
  }

  /** Mints a public link and copies it. Returns the URL, or null when nothing was copied. */
  async copyShareLink(): Promise<string | null> {
    const prismId = this.state.prismId;
    if (prismId === null || this.state.status !== "ready") return null;
    const generation = this.generation;
    const link = await requireApi(this.config.source).createPublicLink(prismId);
    if (generation !== this.generation) return null;
    let url: URL;
    try {
      url = new URL(link.url);
    } catch {
      return null;
    }
    if (url.protocol !== "https:" || url.username !== "" || url.password !== "") return null;
    await this.config.clipboard?.setString(url.href);
    this.patch({ shareUrl: url.href });
    return url.href;
  }

  reset(): void {
    this.generation += 1;
    this.set(EMPTY_PRISM);
  }
}

export interface ThemeSnapshot {
  readonly scheme: ColorScheme;
  readonly colors: ColorTokens;
  readonly fonts: typeof fonts;
  readonly radius: typeof radius;
}

export function themeFor(scheme: ColorScheme): ThemeSnapshot {
  return Object.freeze({ scheme, colors: colors[scheme], fonts, radius });
}

export type PushStatus = "off" | "registered" | "suppressed_incognito" | "no_token";

export interface SettingsState {
  readonly theme: ThemeSnapshot;
  readonly push: PushStatus;
  readonly billing: BillingVisibility;
}

export interface SettingsControllerConfig {
  readonly account: AccountSession;
  readonly push?: PushRegistry;
  readonly platform: MobilePlatform;
  readonly edition: Edition;
  readonly navigator?: Navigator;
  /** Every controller holding per-account data; all are reset before the account changes. */
  readonly scoped?: readonly AccountScoped[];
  readonly initialScheme?: ColorScheme;
}

function pushStatus(outcome: RegistrationOutcome): PushStatus {
  return outcome.kind === "cleared" ? "off" : outcome.kind;
}

export class SettingsScreenController extends Observable<SettingsState> {
  constructor(private readonly config: SettingsControllerConfig) {
    super({
      theme: themeFor(config.initialScheme ?? "dark"),
      push: config.push?.registration ? "registered" : "off",
      billing: billingVisibility(config.platform, config.edition),
    });
  }

  setTheme(scheme: ColorScheme): void {
    if (scheme !== this.state.theme.scheme) this.patch({ theme: themeFor(scheme) });
  }

  toggleTheme(): void {
    this.setTheme(this.state.theme.scheme === "dark" ? "light" : "dark");
  }

  /** Binds push to the live bearer session; incognito suppresses registration entirely. */
  async enablePush(sessionId: string, isIncognito = false): Promise<PushStatus> {
    const outcome = await this.config.account.registerPush(sessionId, isIncognito);
    this.patch({ push: pushStatus(outcome) });
    return this.state.push;
  }

  async disablePush(): Promise<void> {
    await this.config.push?.signOut();
    this.patch({ push: "off" });
  }

  /** App Store 3.1.1 guard for any link the settings screen (or a deep link) would open. */
  canOpenLink(target: string): boolean {
    return canOpenPurchaseTarget(target, this.config.platform, this.config.edition);
  }

  /**
   * Makes `origin` the live account. Per-account screens are wiped first and synchronously, then
   * the old facade is closed and its push device detached by `AccountSession.activate`.
   */
  async switchAccount(origin: string, pair?: TokenPair): Promise<void> {
    this.wipe();
    const api = await this.config.account.activate(origin, pair);
    this.patch({ push: "off" });
    const signedIn = await this.config.account.registry.forOrigin(api.origin).hasStoredSession();
    if (signedIn) this.config.navigator?.signedIn();
    else this.config.navigator?.resetToLogin();
  }

  async signOut(): Promise<void> {
    this.wipe();
    await this.config.account.signOut();
    this.patch({ push: "off" });
    this.config.navigator?.resetToLogin();
  }

  private wipe(): void {
    for (const scoped of this.config.scoped ?? []) scoped.reset();
  }
}
