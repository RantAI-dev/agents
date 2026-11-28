//! Expo app config (`app.config.ts` delegates here so it is typechecked and tested).
//!
//! Sign-in callbacks: Cloud uses a verified HTTPS Universal Link / Android App Link on the Cloud
//! host; on-prem uses the reverse-domain custom scheme with mandatory PKCE. Only `EXPO_PUBLIC_*`
//! variables (plus the public EAS project id) are read, so no secret can be baked in.

import { CUSTOM_SCHEME_REDIRECT_URI } from "../auth/pkce";
import { normalizeServerOrigin } from "../session/origin";

export const APP_IDENTIFIER = "id.rantai.agents";
export const DEFAULT_UNIVERSAL_LINK_HOST = "cloud.rantai.id";
export const UNIVERSAL_LINK_CALLBACK_PATH = "/auth/callback";

export type ConfigEnv = Readonly<Record<string, string | undefined>>;

export interface AndroidIntentFilter {
  readonly action: "VIEW";
  readonly autoVerify: boolean;
  readonly data: ReadonlyArray<{
    readonly scheme: string;
    readonly host?: string;
    readonly pathPrefix?: string;
  }>;
  readonly category: readonly string[];
}

export interface MobileAppConfig {
  readonly name: string;
  readonly slug: string;
  readonly version: string;
  readonly scheme: string;
  readonly orientation: "default";
  readonly userInterfaceStyle: "automatic";
  readonly runtimeVersion: { readonly policy: "appVersion" };
  readonly ios: {
    readonly bundleIdentifier: string;
    readonly supportsTablet: boolean;
    readonly associatedDomains: readonly string[];
    readonly infoPlist: { readonly ITSAppUsesNonExemptEncryption: boolean };
  };
  readonly android: {
    readonly package: string;
    readonly intentFilters: readonly AndroidIntentFilter[];
  };
  readonly extra: {
    readonly defaultOrigin: string | null;
    readonly universalLinkRedirect: string;
    readonly customSchemeRedirect: string;
    readonly eas?: { readonly projectId: string };
  };
}

const HOST_RE = /^(?=.{1,253}$)([a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/;
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

export class AppConfigError extends Error {
  override readonly name = "AppConfigError";
}

function universalLinkHost(env: ConfigEnv): string {
  const host = (env.EXPO_PUBLIC_UNIVERSAL_LINK_HOST ?? DEFAULT_UNIVERSAL_LINK_HOST).trim();
  if (!HOST_RE.test(host)) throw new AppConfigError("EXPO_PUBLIC_UNIVERSAL_LINK_HOST is invalid");
  return host;
}

function defaultOrigin(env: ConfigEnv): string | null {
  const raw = env.EXPO_PUBLIC_DEFAULT_ORIGIN?.trim();
  if (raw === undefined || raw === "") return null;
  return normalizeServerOrigin(raw);
}

export function buildAppConfig(env: ConfigEnv): MobileAppConfig {
  const host = universalLinkHost(env);
  const scheme = new URL(CUSTOM_SCHEME_REDIRECT_URI).protocol.replace(/:$/, "");
  const projectId = env.EAS_PROJECT_ID?.trim();
  if (projectId !== undefined && projectId !== "" && !UUID_RE.test(projectId)) {
    throw new AppConfigError("EAS_PROJECT_ID must be a UUID");
  }
  return {
    name: "RantAI Agents",
    slug: "rantai-agents",
    version: env.EXPO_PUBLIC_APP_VERSION?.trim() || "1.0.0",
    scheme,
    orientation: "default",
    userInterfaceStyle: "automatic",
    runtimeVersion: { policy: "appVersion" },
    ios: {
      bundleIdentifier: APP_IDENTIFIER,
      supportsTablet: true,
      associatedDomains: [`applinks:${host}`],
      infoPlist: { ITSAppUsesNonExemptEncryption: false },
    },
    android: {
      package: APP_IDENTIFIER,
      intentFilters: [
        {
          action: "VIEW",
          autoVerify: true,
          data: [{ scheme: "https", host, pathPrefix: UNIVERSAL_LINK_CALLBACK_PATH }],
          category: ["BROWSABLE", "DEFAULT"],
        },
        {
          // Custom schemes cannot be verified; PKCE + single-use state protect this path.
          action: "VIEW",
          autoVerify: false,
          data: [{ scheme }],
          category: ["BROWSABLE", "DEFAULT"],
        },
      ],
    },
    extra: {
      defaultOrigin: defaultOrigin(env),
      universalLinkRedirect: `https://${host}${UNIVERSAL_LINK_CALLBACK_PATH}`,
      customSchemeRedirect: CUSTOM_SCHEME_REDIRECT_URI,
      ...(projectId ? { eas: { projectId } } : {}),
    },
  };
}
