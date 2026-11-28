//! `@rantai/mobile` foundation: platform-neutral session, auth, stream, Prism, push, and billing
//! policy for the Expo app. Native modules (`expo-secure-store`, `expo-auth-session`,
//! `react-native-webview`, `expo-notifications`) bind to the adapter interfaces at EAS build time.

import { createApiClient } from "@rantai/api-client";
import { type FetchFn, type OriginSessionStore, withBearerRefresh } from "./session/tokenStore";

export * from "./api/accountSession";
export * from "./api/mobileApi";
export * from "./api/refreshTransport";
export * from "./api/runStream";
export * from "./api/tokenExchange";
export * from "./auth/pkce";
export * from "./billing/iapCompliance";
export * from "./config/appConfig";
export * from "./prism/webviewGuard";
export * from "./push/pushRegistry";
export * from "./screens";
export * from "./session/origin";
export * from "./session/tokenStore";
export * from "./stream/sseResume";
export * from "./theme/tokens";

/**
 * Typed API client for one server. Bearer tokens come from that origin's store only; the shared
 * client never sends cookies (`includeCredentials` stays off on mobile).
 */
export function createMobileApiClient(store: OriginSessionStore, fetchFn: FetchFn) {
  const authed = withBearerRefresh(store, fetchFn);
  return createApiClient({
    baseUrl: store.origin,
    fetch: (input, init) => {
      if (input instanceof Request)
        return authed(init === undefined ? input : new Request(input, init));
      return authed(new Request(typeof input === "string" ? input : input.href, init));
    },
  });
}
