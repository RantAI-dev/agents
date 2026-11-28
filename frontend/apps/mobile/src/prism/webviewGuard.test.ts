import { describe, expect, test } from "bun:test";
import {
  InvalidContentOriginError,
  createNavigationPolicy,
  hardenedWebViewProps,
  shouldAllowWebViewLoad,
} from "./webviewGuard";

const CONTENT = "https://content.rantai.id";
const SIGNED = `${CONTENT}/p/0193a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b/v/3?exp=1764300000&sig=AbC-123_xyz`;

describe("shouldAllowWebViewLoad", () => {
  test("allows signed preview URLs on the exact content origin", () => {
    expect(shouldAllowWebViewLoad(SIGNED, CONTENT)).toBe(true);
    expect(shouldAllowWebViewLoad(`${CONTENT}/assets/app.js`, CONTENT)).toBe(true);
    expect(shouldAllowWebViewLoad("https://CONTENT.rantai.id:443/x", CONTENT)).toBe(true);
  });

  test.each([
    "rantai://open?conversation=1",
    "id.rantai.agents://callback?code=x",
    "intent://scan/#Intent;scheme=zxing;package=com.google.zxing;end",
    "file:///etc/passwd",
    "javascript:alert(1)",
    "JavaScript:alert(1)",
    "data:text/html,<script>alert(1)</script>",
    "blob:https://content.rantai.id/uuid",
    "about:blank",
    "https://evil.com",
    "https://evil.com/?next=https://content.rantai.id",
    "https://content.rantai.id.evil.com/",
    "https://evilcontent.rantai.id/",
    "https://cloud.rantai.id/v1/me",
    "http://content.rantai.id/p/1",
    "https://content.rantai.id:8443/p/1",
    "https://user:pw@content.rantai.id/p/1",
    "https://evil.com@content.rantai.id/p/1",
    "https://content.rantai.id\\@evil.com/",
    "https://content.rantai.id/\n",
    " https://content.rantai.id/",
    "//evil.com/",
    "not a url",
    "",
  ])("blocks %s", (url) => {
    expect(shouldAllowWebViewLoad(url, CONTENT)).toBe(false);
  });

  test("fails closed when the configured origin itself is unsafe", () => {
    expect(shouldAllowWebViewLoad("http://content.rantai.id/", "http://content.rantai.id")).toBe(
      false,
    );
    expect(shouldAllowWebViewLoad("file:///x", "file:///")).toBe(false);
  });

  test("dev loopback is allowed only for http://127.0.0.1 exactly", () => {
    const dev = "http://127.0.0.1:5174";
    expect(shouldAllowWebViewLoad(`${dev}/p/1`, dev)).toBe(true);
    expect(shouldAllowWebViewLoad("http://127.0.0.1:9999/p/1", dev)).toBe(false);
    expect(shouldAllowWebViewLoad("http://localhost:5174/p/1", dev)).toBe(false);
    expect(() => createNavigationPolicy("http://localhost:5174")).toThrow(
      InvalidContentOriginError,
    );
  });
});

describe("hardenedWebViewProps", () => {
  test("returns immutable bridge-free props", () => {
    const props = hardenedWebViewProps(SIGNED, CONTENT);
    expect(Object.isFrozen(props)).toBe(true);
    expect(Object.isFrozen(props.originWhitelist)).toBe(true);
    expect(props).toMatchObject({
      sharedCookiesEnabled: false,
      thirdPartyCookiesEnabled: false,
      allowFileAccess: false,
      allowFileAccessFromFileURLs: false,
      allowUniversalAccessFromFileURLs: false,
      setSupportMultipleWindows: false,
      mixedContentMode: "never",
      allowsLinkPreview: false,
      javaScriptBridgeEnabled: false,
      incognito: true,
      cacheEnabled: false,
    });
    expect(props.originWhitelist).toEqual([CONTENT]);
    expect("onMessage" in props).toBe(false);
    expect("injectedJavaScript" in props).toBe(false);
    expect(() => {
      (props as { allowFileAccess: boolean }).allowFileAccess = true;
    }).toThrow();
  });

  test("navigation handler enforces the same policy", () => {
    const props = hardenedWebViewProps(SIGNED, CONTENT);
    expect(props.onShouldStartLoadWithRequest({ url: SIGNED })).toBe(true);
    expect(props.onShouldStartLoadWithRequest({ url: "intent://x#Intent;end" })).toBe(false);
    expect(props.onShouldStartLoadWithRequest({ url: "https://evil.com" })).toBe(false);
  });

  test("refuses an off-origin initial source", () => {
    expect(() => hardenedWebViewProps("https://evil.com/p", CONTENT)).toThrow(
      InvalidContentOriginError,
    );
  });
});
