import { describe, expect, test } from "bun:test";
import type { MemoryDto, PersonalizationDto } from "@rantai/api-client";
import { json, mockApi } from "../../lib/testing";
import { creditBreakdown, formatMoney, planSummary, startCheckout } from "./billing";
import {
  DEFAULT_PERSONALIZATION,
  addMemory,
  personalizationPatch,
  removeMemory,
  savePersonalization,
} from "./personalization";

const SAVED: PersonalizationDto = {
  displayRole: "Contract lawyer",
  nickname: "",
  workType: "",
  stylePreferences: "Be concise.",
  memoryEnabled: true,
  sensitiveTopicsEnabled: false,
  preferencesJson: {},
  updatedAt: "2026-11-28T08:30:00.000Z",
};

const MEMORY: MemoryDto = {
  id: "0193b5c2-0000-7000-8000-000000000101",
  source: "user",
  content: "Prefers Bahasa Indonesia summaries",
  createdAt: "2026-11-28T08:30:00.000Z",
  projectId: null,
};

describe("personalization", () => {
  test("PATCH carries only changed fields", () => {
    expect(personalizationPatch(SAVED, SAVED)).toEqual({});
    expect(
      personalizationPatch(SAVED, { ...SAVED, memoryEnabled: false, stylePreferences: "x" }),
    ).toEqual({
      memoryEnabled: false,
      stylePreferences: "x",
    });
    expect(DEFAULT_PERSONALIZATION.memoryEnabled).toBe(true);
  });

  test("save sends PATCH /v1/me/personalization and returns the server copy", async () => {
    const next = { ...SAVED, memoryEnabled: false, updatedAt: "2026-11-28T09:00:00.000Z" };
    const { api, seen } = mockApi(() => json(next));
    expect(await savePersonalization(api, SAVED, { ...SAVED, memoryEnabled: false })).toEqual(next);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ["PATCH", "/v1/me/personalization", { memoryEnabled: false }],
    ]);
  });

  test("an unchanged draft makes no request", async () => {
    const { api, seen } = mockApi(() => json(SAVED));
    expect(await savePersonalization(api, SAVED, SAVED)).toBe(SAVED);
    expect(seen).toHaveLength(0);
  });
});

describe("memories", () => {
  test("add posts content and prepends; remove deletes by id", async () => {
    const { api, seen } = mockApi((req) =>
      req.method === "DELETE" ? new Response(null, { status: 204 }) : json(MEMORY, 201),
    );
    const list = await addMemory(api, [], "  Prefers Bahasa Indonesia summaries ");
    expect(list).toEqual([MEMORY]);
    expect(await removeMemory(api, list, MEMORY.id)).toEqual([]);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ["POST", "/v1/memories", { content: "Prefers Bahasa Indonesia summaries" }],
      ["DELETE", `/v1/memories/${MEMORY.id}`, null],
    ]);
  });

  test("blank memories are ignored", async () => {
    const { api, seen } = mockApi(() => json(MEMORY, 201));
    expect(await addMemory(api, [MEMORY], "   ")).toEqual([MEMORY]);
    expect(seen).toHaveLength(0);
  });
});

describe("billing", () => {
  test("formats whole-rupiah prices and credit balances", () => {
    expect(formatMoney({ amount: 199000, currency: "IDR" })).toBe("Rp 199.000");
    expect(
      planSummary({
        tier: "pro",
        price: { amount: 199000, currency: "IDR" },
        allowedModels: [],
        frontierCredits: 4000,
        headroomMultiplier: 2,
        isSoloFeatures: true,
        isTeamCollab: false,
        isPerSeat: false,
        isPooled: false,
      }),
    ).toBe("Rp 199.000 / month · 4,000 credits each month");
    expect(
      creditBreakdown({
        includedRemaining: 2580,
        pooledRemaining: 0,
        topupRemaining: 120,
        totalRemaining: 2700,
      }),
    ).toEqual({ total: "2,700 credits left", detail: "2,580 included · 120 extra" });
  });

  test("checkout sends an Idempotency-Key", async () => {
    const { api, seen } = mockApi(() =>
      json({
        orderId: "o1",
        externalOrderId: "RAI-1",
        amount: { amount: 199000, currency: "IDR" },
        creditsGranted: 0,
        status: "pending",
      }),
    );
    await startCheckout(api, { kind: "plan", tier: "pro" }, "idem-1");
    expect(seen[0]?.headers.get("Idempotency-Key")).toBe("idem-1");
    expect(seen[0]?.body).toEqual({ kind: "plan", tier: "pro" });
  });
});
