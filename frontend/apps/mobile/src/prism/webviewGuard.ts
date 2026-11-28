//! Prism previews render in a dedicated, ephemeral, bridge-free WebView. Navigation is allowed
//! only to the exact content origin (signed single-version URLs, ≤5 min); every other scheme or
//! host — `rantai://`, `intent://`, `file:`, `javascript:`, `data:`, third parties — is blocked.
//! No API cookies or bearer tokens are ever attached to this WebView.

import { isLoopbackHost } from "../session/origin";

export interface WebViewNavigationRequest {
  readonly url: string;
  readonly isTopFrame?: boolean;
  readonly navigationType?: string;
}

/** Shape `react-native-webview` expects for `onShouldStartLoadWithRequest`. */
export interface WebViewNavigationPolicy {
  readonly contentOrigin: string;
  shouldStartLoad(request: WebViewNavigationRequest): boolean;
}

export class InvalidContentOriginError extends Error {
  override readonly name = "InvalidContentOriginError";
}

/** Content origin must be a bare `https:` origin, or `http://127.0.0.1:<port>` for local dev. */
export function normalizeContentOrigin(input: string): string {
  let url: URL;
  try {
    url = new URL(input);
  } catch {
    throw new InvalidContentOriginError("content origin is not a valid URL");
  }
  const devLoopback = url.protocol === "http:" && url.hostname === "127.0.0.1";
  if (url.protocol !== "https:" && !devLoopback) {
    throw new InvalidContentOriginError("content origin must use https");
  }
  if (url.username !== "" || url.password !== "") {
    throw new InvalidContentOriginError("content origin must not embed credentials");
  }
  if ((url.pathname !== "/" && url.pathname !== "") || url.search !== "" || url.hash !== "") {
    throw new InvalidContentOriginError("content origin must be a bare origin");
  }
  if (url.protocol === "https:" && isLoopbackHost(url.hostname) && url.hostname !== "127.0.0.1") {
    throw new InvalidContentOriginError("content origin must not be a loopback alias");
  }
  return url.origin;
}

/** WHATWG URL parsing silently strips tabs/newlines and treats `\` as `/`; refuse instead. */
export function hasUnsafeCharacters(url: string): boolean {
  for (let i = 0; i < url.length; i += 1) {
    const c = url.charCodeAt(i);
    if (c <= 0x20 || c === 0x7f || c === 0x5c) return true;
  }
  return false;
}

/**
 * True only for `https:` (or dev `http://127.0.0.1`) URLs whose origin is byte-identical to the
 * configured content origin and that carry no userinfo. Fails closed on anything unparsable.
 */
export function shouldAllowWebViewLoad(url: string, allowedContentOrigin: string): boolean {
  let allowed: string;
  try {
    allowed = normalizeContentOrigin(allowedContentOrigin);
  } catch {
    return false;
  }
  if (hasUnsafeCharacters(url)) return false;
  let target: URL;
  try {
    target = new URL(url);
  } catch {
    return false;
  }
  if (target.protocol !== "https:" && target.protocol !== "http:") return false;
  if (target.username !== "" || target.password !== "") return false;
  return target.origin === allowed;
}

export function createNavigationPolicy(contentOrigin: string): WebViewNavigationPolicy {
  const normalized = normalizeContentOrigin(contentOrigin);
  return Object.freeze({
    contentOrigin: normalized,
    shouldStartLoad: (request: WebViewNavigationRequest) =>
      shouldAllowWebViewLoad(request.url, normalized),
  });
}

export interface HardenedWebViewProps {
  readonly source: { readonly uri: string };
  readonly originWhitelist: readonly string[];
  readonly onShouldStartLoadWithRequest: (request: WebViewNavigationRequest) => boolean;
  readonly incognito: true;
  readonly cacheEnabled: false;
  readonly sharedCookiesEnabled: false;
  readonly thirdPartyCookiesEnabled: false;
  readonly allowFileAccess: false;
  readonly allowFileAccessFromFileURLs: false;
  readonly allowUniversalAccessFromFileURLs: false;
  readonly setSupportMultipleWindows: false;
  readonly javaScriptCanOpenWindowsAutomatically: false;
  readonly mixedContentMode: "never";
  readonly allowsLinkPreview: false;
  readonly allowsBackForwardNavigationGestures: false;
  readonly geolocationEnabled: false;
  readonly webviewDebuggingEnabled: false;
  readonly allowsAirPlayForMediaPlayback: false;
  readonly dataDetectorTypes: "none";
  /** Marker for the binding layer: never pass `onMessage` / `injectedJavaScript*`. */
  readonly javaScriptBridgeEnabled: false;
}

/**
 * Immutable props for the Prism WebView. Throws when the preview URL itself is off-origin, so a
 * bad URL can never become the initial `source`.
 */
export function hardenedWebViewProps(
  previewUrl: string,
  contentOrigin: string,
): HardenedWebViewProps {
  const policy = createNavigationPolicy(contentOrigin);
  if (!policy.shouldStartLoad({ url: previewUrl, isTopFrame: true })) {
    throw new InvalidContentOriginError("preview URL is not on the content origin");
  }
  return Object.freeze({
    source: Object.freeze({ uri: previewUrl }),
    originWhitelist: Object.freeze([policy.contentOrigin]),
    onShouldStartLoadWithRequest: policy.shouldStartLoad,
    incognito: true,
    cacheEnabled: false,
    sharedCookiesEnabled: false,
    thirdPartyCookiesEnabled: false,
    allowFileAccess: false,
    allowFileAccessFromFileURLs: false,
    allowUniversalAccessFromFileURLs: false,
    setSupportMultipleWindows: false,
    javaScriptCanOpenWindowsAutomatically: false,
    mixedContentMode: "never",
    allowsLinkPreview: false,
    allowsBackForwardNavigationGestures: false,
    geolocationEnabled: false,
    webviewDebuggingEnabled: false,
    allowsAirPlayForMediaPlayback: false,
    dataDetectorTypes: "none",
    javaScriptBridgeEnabled: false,
  });
}
