import { describe, expect, test } from "bun:test";
import eas from "../../eas.json";
import { CUSTOM_SCHEME_REDIRECT_URI, parseAuthorizationCallback } from "../auth/pkce";
import { InvalidOriginError, normalizeServerOrigin } from "../session/origin";
import { APP_IDENTIFIER, AppConfigError, buildAppConfig } from "./appConfig";

const SECRETISH = /rs[ar]_|secret|password|private[_-]?key|BEGIN [A-Z ]*KEY|api[_-]?key/i;

describe("buildAppConfig", () => {
  test("wires Universal Links, verified App Links, and the on-prem PKCE scheme", () => {
    const config = buildAppConfig({});
    expect(config.ios.bundleIdentifier).toBe(APP_IDENTIFIER);
    expect(config.android.package).toBe(APP_IDENTIFIER);
    expect(config.ios.associatedDomains).toEqual(["applinks:cloud.rantai.id"]);
    const [https, custom] = config.android.intentFilters;
    expect(https?.autoVerify).toBe(true);
    expect(https?.data).toEqual([
      { scheme: "https", host: "cloud.rantai.id", pathPrefix: "/auth/callback" },
    ]);
    expect(custom?.data).toEqual([{ scheme: config.scheme }]);
    expect(`${config.scheme}://callback`).toBe(CUSTOM_SCHEME_REDIRECT_URI);
    expect(config.extra.universalLinkRedirect).toBe("https://cloud.rantai.id/auth/callback");
    expect(config.extra.defaultOrigin).toBeNull();
  });

  test("the configured callbacks are the ones the PKCE flow accepts", () => {
    const config = buildAppConfig({});
    for (const redirectUri of [
      config.extra.universalLinkRedirect,
      config.extra.customSchemeRedirect,
    ]) {
      const result = parseAuthorizationCallback(`${redirectUri}?state=s&code=${"c".repeat(20)}`, {
        redirectUri,
        state: "s",
      });
      expect(result).toEqual({ ok: true, code: "c".repeat(20) });
    }
  });

  test("on-prem builds point Universal Links at their own host", () => {
    const config = buildAppConfig({
      EXPO_PUBLIC_UNIVERSAL_LINK_HOST: "agents.company.corp",
      EXPO_PUBLIC_DEFAULT_ORIGIN: "https://Agents.Company.Corp/",
    });
    expect(config.ios.associatedDomains).toEqual(["applinks:agents.company.corp"]);
    expect(config.extra.defaultOrigin).toBe("https://agents.company.corp");
  });

  test("ignores every non-public variable, so secrets in the build env never reach the bundle", () => {
    const config = buildAppConfig({
      EXPO_PUBLIC_DEFAULT_ORIGIN: "https://cloud.rantai.id",
      MIDTRANS_SERVER_KEY: "secret-server-key",
      RANTAI_REFRESH_TOKEN: "rsr_leak",
      EXPO_TOKEN: "expo-ci-token",
      EAS_PROJECT_ID: "0193a000-0000-7000-8000-000000000042",
    });
    const serialized = JSON.stringify(config);
    expect(serialized).not.toMatch(SECRETISH);
    expect(serialized).not.toContain("expo-ci-token");
    expect(config.extra.eas).toEqual({ projectId: "0193a000-0000-7000-8000-000000000042" });
  });

  test("rejects malformed public values loudly", () => {
    expect(() => buildAppConfig({ EXPO_PUBLIC_DEFAULT_ORIGIN: "http://cloud.rantai.id" })).toThrow(
      InvalidOriginError,
    );
    expect(() => buildAppConfig({ EXPO_PUBLIC_UNIVERSAL_LINK_HOST: "https://x.y/z" })).toThrow(
      AppConfigError,
    );
    expect(() => buildAppConfig({ EAS_PROJECT_ID: "not-a-uuid" })).toThrow(AppConfigError);
  });
});

describe("eas.json", () => {
  type Profile = {
    extends?: string;
    env?: Record<string, string>;
    ios?: Record<string, unknown>;
    android?: Record<string, unknown>;
  };
  const profiles = eas.build as Record<string, Profile>;

  const resolvedEnv = (name: string): Record<string, string> => {
    const profile = profiles[name];
    if (profile === undefined) return {};
    const parent = profile.extends ? resolvedEnv(profile.extends) : {};
    return { ...parent, ...profile.env };
  };

  test("defines development, preview, and production build profiles plus submit", () => {
    for (const name of ["development", "preview", "production"]) {
      expect(profiles[name]).toBeDefined();
    }
    expect(eas.cli.appVersionSource).toBe("remote");
    expect(eas.submit.production).toBeDefined();
  });

  test("production auto-increments iOS and Android build numbers", () => {
    expect(profiles.production?.ios?.autoIncrement).toBe(true);
    expect(profiles.production?.android?.autoIncrement).toBe(true);
    expect(profiles.production?.android?.buildType).toBe("app-bundle");
  });

  test("every profile resolves a valid EXPO_PUBLIC_DEFAULT_ORIGIN and builds a config", () => {
    for (const name of ["development", "preview", "production"]) {
      const env = resolvedEnv(name);
      const origin = env.EXPO_PUBLIC_DEFAULT_ORIGIN ?? "";
      expect(() => normalizeServerOrigin(origin)).not.toThrow();
      expect(buildAppConfig(env).extra.defaultOrigin).toBe(normalizeServerOrigin(origin));
    }
  });

  test("contains no hard-coded secrets and only public env variables", () => {
    expect(JSON.stringify(eas)).not.toMatch(SECRETISH);
    for (const name of Object.keys(profiles)) {
      for (const key of Object.keys(profiles[name]?.env ?? {})) {
        expect(key.startsWith("EXPO_PUBLIC_")).toBe(true);
      }
    }
  });
});
