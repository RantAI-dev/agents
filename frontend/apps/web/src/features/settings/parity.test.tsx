import { describe, expect, test } from "bun:test";
import type { MeProfileDto, UsageSummaryDto, UserSessionDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { SAMPLE_USER } from "../workspace/data";
import { loadSessions, profileDraft, profilePatch, saveProfile, signOutSession } from "./account";
import { AccountPane } from "./panes/AccountPane";
import {
  DEFAULT_PREFERENCES,
  mergePreferences,
  readPreferences,
  savePreferences,
} from "./preferences";
import { formatCost, formatCount, modelName, modelShares, usageKpis } from "./usage";

const ME: MeProfileDto = {
  userId: "0193b5c2-0000-7000-8000-0000000000u1",
  tenantId: "0193b5c2-0000-7000-8000-0000000000t1",
  tenantName: "Acme",
  email: "ana@acme.test",
  displayName: "Ana Putri",
  nickname: "Ana",
  workType: "",
  roleSlug: "member",
  planTier: "pro",
  isAdmin: false,
  motion: { authoring: true, review: true, proposals: true, export: true },
};

function session(over: Partial<UserSessionDto>): UserSessionDto {
  return {
    id: "s1",
    clientKind: "web",
    deviceLabel: "Chrome on Linux",
    transport: "cookie",
    isCurrent: false,
    createdAt: "2026-11-20T08:00:00.000Z",
    updatedAt: "2026-11-27T08:00:00.000Z",
    ...over,
  };
}

describe("account", () => {
  test("Save PATCHes /v1/me with only the changed, trimmed fields", async () => {
    const saved = profileDraft(ME);
    const draft = { ...saved, nickname: " Nana ", workType: "Legal" };
    expect(profilePatch(saved, { ...saved, displayName: "  " })).toEqual({});
    const { api, seen } = mockApi((req) => json({ ...ME, ...(req.body as object) }));
    const next = await saveProfile(api, saved, draft);
    expect(seen[0]?.method).toBe("PATCH");
    expect(seen[0]?.path).toBe("/v1/me");
    expect(seen[0]?.body).toEqual({ nickname: "Nana", workType: "Legal" });
    expect(next?.nickname).toBe("Nana");
    expect(await saveProfile(api, saved, saved)).toBeNull();
    expect(seen).toHaveLength(1);
  });

  test("sessions load current-first and Sign out revokes by id", async () => {
    const old = session({ id: "old", updatedAt: "2026-11-01T00:00:00.000Z" });
    const now = session({ id: "me", isCurrent: true, updatedAt: "2026-11-02T00:00:00.000Z" });
    const recent = session({ id: "recent", updatedAt: "2026-11-27T00:00:00.000Z" });
    const { api, seen } = mockApi((req) =>
      req.method === "GET"
        ? json({ data: [old, recent, now] })
        : new Response(null, { status: 204 }),
    );
    const list = await loadSessions(api);
    expect(list.map((s) => s.id)).toEqual(["me", "recent", "old"]);
    expect((await signOutSession(api, list, "old")).map((s) => s.id)).toEqual(["me", "recent"]);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      "GET /v1/me/sessions",
      "DELETE /v1/me/sessions/old",
    ]);
  });

  test("the pane shows the real profile and per-session Sign out, never for this device", () => {
    const html = renderToStaticMarkup(
      <AccountPane
        api={mockApi(() => json({})).api}
        user={SAMPLE_USER}
        initialMe={ME}
        initialSessions={[
          session({ id: "me", isCurrent: true }),
          session({ id: "x", deviceLabel: "Safari on iPhone" }),
        ]}
      />,
    );
    expect(html).toContain('value="Ana Putri"');
    expect(html).toContain("Acme · member");
    expect(html).toContain("This device");
    expect(html).toContain('aria-label="Sign out Safari on iPhone"');
    expect(html).not.toContain('aria-label="Sign out Chrome on Linux"');
    expect(html).not.toContain("Nov 24, 09:42");
  });
});

describe("usage", () => {
  const SUMMARY: UsageSummaryDto = {
    scope: "workspace",
    windowDays: 30,
    totalRequests: 1250,
    totalInputTokens: 900_000,
    totalOutputTokens: 100_000,
    totalCostMicroUsd: 4_560_000,
    byDay: [],
    byModel: [
      {
        model: "nano",
        requests: 250,
        inputTokens: 150_000,
        outputTokens: 50_000,
        costMicroUsd: 500_000,
      },
      {
        model: "prime",
        requests: 1000,
        inputTokens: 750_000,
        outputTokens: 50_000,
        costMicroUsd: 4_060_000,
      },
    ],
  };

  test("summary comes from GET /v1/usage/summary", async () => {
    const { api, seen } = mockApi(() => json(SUMMARY));
    expect(await api.getUsageSummary()).toEqual(SUMMARY);
    expect(seen[0]?.path).toBe("/v1/usage/summary");
  });

  test("KPIs and per-model shares are computed from the real totals", () => {
    expect(usageKpis(SUMMARY)).toEqual([
      { label: "Requests", value: "1.3K" },
      { label: "Input tokens", value: "900K" },
      { label: "Output tokens", value: "100K" },
      { label: "Estimated cost", value: "$4.56" },
    ]);
    const shares = modelShares(SUMMARY);
    expect(shares.map((s) => [s.label, s.percent])).toEqual([
      ["RantAI Prime", 80],
      ["RantAI Nano", 20],
    ]);
    expect(["decision", "safety", "kimi-k3.1-pro"].map(modelName)).toEqual([
      "Decision",
      "Safety check",
      "Kimi K3.1 Pro",
    ]);
    expect(formatCost(10)).toBe("<$0.01");
    expect(formatCost(0)).toBe("$0.00");
    expect(formatCount(12_500_000)).toBe("13M");
    expect(modelShares({ ...SUMMARY, totalInputTokens: 0, totalOutputTokens: 0 })[0]?.percent).toBe(
      0,
    );
  });
});

describe("preferences", () => {
  test("reads leniently and keeps unknown keys on save", async () => {
    expect(readPreferences(null)).toEqual(DEFAULT_PREFERENCES);
    const read = readPreferences({ chatWidth: "wide", prisms: false, emailShared: "yes" });
    expect(read.chatWidth).toBe("wide");
    expect(read.prisms).toBe(false);
    expect(read.emailShared).toBe(false);
    expect(mergePreferences({ beta: 1 }, read)).toMatchObject({ beta: 1, chatWidth: "wide" });

    const { api, seen } = mockApi((req) =>
      json({ preferencesJson: (req.body as { preferencesJson: unknown }).preferencesJson }),
    );
    const stored = await savePreferences(api, { beta: 1 }, { ...read, improveModels: true });
    expect(seen[0]?.method).toBe("PATCH");
    expect(seen[0]?.path).toBe("/v1/me/personalization");
    expect(seen[0]?.body).toEqual({ preferencesJson: { ...read, improveModels: true, beta: 1 } });
    expect(readPreferences(stored).improveModels).toBe(true);
  });
});
