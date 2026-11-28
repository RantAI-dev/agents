import { describe, expect, test } from "bun:test";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { OriginSessionStore, colors, createMobileApiClient, fonts, radius } from "./index";

const SRC = import.meta.dir;

function sources(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) sources(full, out);
    else if (/\.ts$/.test(entry) && !entry.endsWith(".test.ts")) out.push(full);
  }
  return out;
}

describe("mobile boundaries", () => {
  // `frontend/scripts/check-boundaries.ts` only walks `packages/`; this keeps the mobile app honest.
  test("imports only shared packages, never web/DOM code", () => {
    const allowed = new Set(["@rantai/contracts", "@rantai/api-client", "@rantai/ui/tokens.json"]);
    const violations: string[] = [];
    for (const file of sources(SRC)) {
      const src = readFileSync(file, "utf8");
      for (const m of src.matchAll(/(?:from|import)\s+["']([^"']+)["']/g)) {
        const spec = m[1] ?? "";
        if (spec.startsWith(".")) continue;
        if (!allowed.has(spec)) violations.push(`${relative(SRC, file)} imports ${spec}`);
      }
      const code = src.replace(/\/\/.*$/gm, "").replace(/\/\*[\s\S]*?\*\//g, "");
      if (/\b(window|document|EventSource|localStorage|sessionStorage)\b/.test(code)) {
        violations.push(`${relative(SRC, file)} references a DOM global`);
      }
    }
    expect(violations).toEqual([]);
  });
});

describe("theme tokens", () => {
  test("maps web tokens to React Native values", () => {
    expect(colors.dark.accent).toMatch(/^#[0-9A-F]{6}$/i);
    expect(radius.md).toBe(10);
    expect(fonts.sans).toBe("Inter");
    expect(fonts.mono).toBe("JetBrains Mono");
  });
});

describe("createMobileApiClient", () => {
  test("sends the origin's bearer token, never cookies", async () => {
    const items = new Map<string, string>();
    const store = new OriginSessionStore({
      origin: "https://cloud.rantai.id",
      secureStore: {
        getItem: async (k) => items.get(k) ?? null,
        setItem: async (k, v) => {
          items.set(k, v);
        },
        deleteItem: async (k) => {
          items.delete(k);
        },
      },
      refresh: async () => ({ kind: "revoked" }),
    });
    await store.setSession({ accessToken: "rsa_mobile", refreshToken: "rsr_mobile" });
    const seen: Array<{ auth: string | null; cookie: string | null }> = [];
    const client = createMobileApiClient(store, async (req) => {
      seen.push({ auth: req.headers.get("Authorization"), cookie: req.headers.get("Cookie") });
      return new Response(
        JSON.stringify({
          status: "ok",
          edition: "cloud",
          version: "0.1.0",
          checkedAt: "2026-11-28T00:00:00.000Z",
          sandbox: { hasKvm: true, hasRunsc: false, selectedDriver: "cube_sandbox_kvm" },
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    });
    const res = await client.GET("/v1/health", { headers: { Cookie: "__Host-rantai_session=x" } });
    expect(res.data?.status).toBe("ok");
    expect(seen).toHaveLength(1);
    expect(seen[0]?.auth).toBe("Bearer rsa_mobile");
    expect(seen[0]?.cookie).toBeNull();
  });
});
