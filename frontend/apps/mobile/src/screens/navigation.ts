//! Root navigation: a typed route stack, the bottom tab bar, and deep-link routing.
//!
//! The reducer is pure so React Navigation (or a plain `useReducer`) can host it. Deep links are
//! parsed fail-closed: unknown schemes, hosts, paths, or ids yield null, never a best guess. A
//! content link that arrives while signed out is parked and replayed after sign-in.

import { CUSTOM_SCHEME_REDIRECT_URI } from "../auth/pkce";
import { DEFAULT_UNIVERSAL_LINK_HOST, UNIVERSAL_LINK_CALLBACK_PATH } from "../config/appConfig";
import { hasUnsafeCharacters } from "../prism/webviewGuard";

export type MobileRoute =
  | { readonly name: "login" }
  | { readonly name: "chats" }
  | { readonly name: "chat_thread"; readonly chatId: string }
  | { readonly name: "agents" }
  | { readonly name: "projects" }
  | { readonly name: "prism_viewer"; readonly prismId: string }
  | { readonly name: "settings" };

export type RouteName = MobileRoute["name"];
export type TabKey = "chats" | "agents" | "projects" | "settings";

export interface TabItem {
  readonly key: TabKey;
  readonly label: string;
  readonly route: MobileRoute;
}

export const TABS: readonly TabItem[] = Object.freeze([
  { key: "chats", label: "Chats", route: { name: "chats" } },
  { key: "agents", label: "Agents", route: { name: "agents" } },
  { key: "projects", label: "Projects", route: { name: "projects" } },
  { key: "settings", label: "Settings", route: { name: "settings" } },
]);

/** The stack is never empty; its first entry is either `login` or a tab root. */
export interface NavigationState {
  readonly stack: readonly MobileRoute[];
}

export type NavigationAction =
  | { readonly type: "push"; readonly route: MobileRoute }
  | { readonly type: "pop" }
  | { readonly type: "replace"; readonly route: MobileRoute }
  | { readonly type: "select_tab"; readonly tab: TabKey }
  | { readonly type: "reset_to_login" };

export const LOGIN_STATE: NavigationState = Object.freeze({
  stack: Object.freeze([{ name: "login" } as const]),
});

export function sameRoute(a: MobileRoute, b: MobileRoute): boolean {
  if (a.name === "chat_thread" && b.name === "chat_thread") return a.chatId === b.chatId;
  if (a.name === "prism_viewer" && b.name === "prism_viewer") return a.prismId === b.prismId;
  return a.name === b.name;
}

function tabFor(key: TabKey): TabItem {
  const tab = TABS.find((t) => t.key === key);
  if (tab === undefined) throw new Error(`unknown tab ${key}`);
  return tab;
}

function isTabRoot(route: MobileRoute): boolean {
  return TABS.some((t) => sameRoute(t.route, route));
}

export function currentRoute(state: NavigationState): MobileRoute {
  return state.stack[state.stack.length - 1] ?? { name: "login" };
}

/** The tab whose root sits at the bottom of the stack, or null on the login screen. */
export function activeTab(state: NavigationState): TabKey | null {
  const root = state.stack[0];
  if (root === undefined) return null;
  return TABS.find((t) => sameRoute(t.route, root))?.key ?? null;
}

/** Tab bar shows on tab roots only; pushed detail screens (thread, Prism) are full-screen. */
export function isTabBarVisible(state: NavigationState): boolean {
  return state.stack.length === 1 && isTabRoot(currentRoute(state));
}

export function navigationReducer(
  state: NavigationState,
  action: NavigationAction,
): NavigationState {
  switch (action.type) {
    case "push": {
      // A double tap must not stack the same screen twice.
      if (sameRoute(currentRoute(state), action.route)) return state;
      if (action.route.name === "login") return LOGIN_STATE;
      if (currentRoute(state).name === "login") return state;
      return { stack: [...state.stack, action.route] };
    }
    case "pop":
      return state.stack.length <= 1 ? state : { stack: state.stack.slice(0, -1) };
    case "replace": {
      if (action.route.name === "login") return LOGIN_STATE;
      if (state.stack.length <= 1) {
        return isTabRoot(action.route) ? { stack: [action.route] } : state;
      }
      return { stack: [...state.stack.slice(0, -1), action.route] };
    }
    case "select_tab":
      return { stack: [tabFor(action.tab).route] };
    case "reset_to_login":
      return LOGIN_STATE;
  }
}

export type DeepLink =
  | { readonly kind: "route"; readonly stack: readonly MobileRoute[] }
  /** Raw callback URL; `PkceFlow.acceptCallback` performs every check on it. */
  | { readonly kind: "auth_callback"; readonly url: string };

export interface DeepLinkConfig {
  /** Custom schemes without `:`, e.g. `id.rantai.agents`. */
  readonly schemes: readonly string[];
  /** Verified Universal Link / App Link hosts. */
  readonly webHosts: readonly string[];
}

export const DEFAULT_DEEP_LINK_CONFIG: DeepLinkConfig = Object.freeze({
  schemes: Object.freeze([new URL(CUSTOM_SCHEME_REDIRECT_URI).protocol.replace(/:$/, "")]),
  webHosts: Object.freeze([DEFAULT_UNIVERSAL_LINK_HOST]),
});

const ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/;
/** WHATWG parsing resolves `..` (also `%2e%2e`) before we see the path; refuse such input. */
const DOT_SEGMENT_RE = /\/(?:\.|%2e){1,2}(?:[/?#]|$)/i;

function linkSegments(url: URL, config: DeepLinkConfig): string[] | null {
  const scheme = url.protocol.replace(/:$/, "").toLowerCase();
  if (url.username !== "" || url.password !== "") return null;
  const path = url.pathname.split("/").filter((s) => s !== "");
  if (scheme === "https") {
    if (url.port !== "" || !config.webHosts.includes(url.hostname.toLowerCase())) return null;
    return path;
  }
  if (!config.schemes.map((s) => s.toLowerCase()).includes(scheme)) return null;
  // `scheme://chat/123` parses with host `chat`; `scheme:/chat/123` has none.
  return url.hostname === "" ? path : [url.hostname.toLowerCase(), ...path];
}

const CALLBACK_SEGMENTS = UNIVERSAL_LINK_CALLBACK_PATH.split("/").filter((s) => s !== "");

function isCallback(segments: readonly string[], https: boolean): boolean {
  const same = (expected: readonly string[]) =>
    segments.length === expected.length && expected.every((s, i) => segments[i] === s);
  // The custom-scheme redirect is `scheme://callback`; Universal Links use `/auth/callback`.
  return same(CALLBACK_SEGMENTS) || (!https && same(["callback"]));
}

export function parseDeepLink(
  raw: string,
  config: DeepLinkConfig = DEFAULT_DEEP_LINK_CONFIG,
): DeepLink | null {
  if (hasUnsafeCharacters(raw) || DOT_SEGMENT_RE.test(raw)) return null;
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return null;
  }
  const segments = linkSegments(url, config);
  if (segments === null) return null;
  if (isCallback(segments, url.protocol === "https:")) return { kind: "auth_callback", url: raw };
  if (url.hash !== "") return null;
  const [head, id, ...rest] = segments;
  if (rest.length > 0) return null;
  if (id === undefined) {
    const tab = TABS.find((t) => t.key === head);
    return tab === undefined ? null : { kind: "route", stack: [tab.route] };
  }
  if (!ID_RE.test(id)) return null;
  if (head === "chat" || head === "chats") {
    return { kind: "route", stack: [{ name: "chats" }, { name: "chat_thread", chatId: id }] };
  }
  if (head === "prism" || head === "prisms") {
    return { kind: "route", stack: [{ name: "chats" }, { name: "prism_viewer", prismId: id }] };
  }
  return null;
}

export type NavigationListener = (state: NavigationState) => void;

export class Navigator {
  private current: NavigationState = LOGIN_STATE;
  private parked: DeepLink | null = null;
  private readonly listeners = new Set<NavigationListener>();

  constructor(private readonly config: DeepLinkConfig = DEFAULT_DEEP_LINK_CONFIG) {}

  get state(): NavigationState {
    return this.current;
  }

  get route(): MobileRoute {
    return currentRoute(this.current);
  }

  /** A content link received while signed out; replayed by `signedIn()`. */
  get pendingDeepLink(): DeepLink | null {
    return this.parked;
  }

  subscribe(listener: NavigationListener): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  dispatch(action: NavigationAction): void {
    const next = navigationReducer(this.current, action);
    if (next === this.current) return;
    this.current = next;
    for (const listener of this.listeners) listener(next);
  }

  push(route: MobileRoute): void {
    this.dispatch({ type: "push", route });
  }

  pop(): void {
    this.dispatch({ type: "pop" });
  }

  replace(route: MobileRoute): void {
    this.dispatch({ type: "replace", route });
  }

  selectTab(tab: TabKey): void {
    this.dispatch({ type: "select_tab", tab });
  }

  /** Sign-out or account switch: also drops any parked link from the previous account. */
  resetToLogin(): void {
    this.parked = null;
    this.dispatch({ type: "reset_to_login" });
  }

  /** Leaves login for the Chats tab, or for the content link that was parked while signed out. */
  signedIn(): void {
    const parked = this.parked;
    this.parked = null;
    this.setStack(parked?.kind === "route" ? parked.stack : [{ name: "chats" }]);
  }

  /**
   * Routes an incoming URL. Auth callbacks are returned for the login controller and never move
   * the stack; content links navigate when signed in and are parked otherwise.
   */
  openDeepLink(raw: string, isSignedIn: boolean): DeepLink | null {
    const link = parseDeepLink(raw, this.config);
    if (link === null || link.kind === "auth_callback") return link;
    if (!isSignedIn) {
      this.parked = link;
      this.dispatch({ type: "reset_to_login" });
      return link;
    }
    this.setStack(link.stack);
    return link;
  }

  private setStack(stack: readonly MobileRoute[]): void {
    const [root, ...rest] = stack;
    if (root === undefined) return;
    const tab = TABS.find((t) => sameRoute(t.route, root));
    if (tab === undefined) return;
    this.dispatch({ type: "select_tab", tab: tab.key });
    for (const route of rest) this.dispatch({ type: "push", route });
  }
}
