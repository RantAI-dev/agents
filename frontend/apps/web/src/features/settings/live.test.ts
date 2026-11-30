import { describe, expect, test } from "bun:test";
import type { MemoryDto, PersonalizationDto } from "@rantai/api-client";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { creditBreakdown, formatMoney, planSummary, startCheckout } from "./billing";
import { MemoryStudioView } from "./panes/MemoryStudioView";
import {
  DEFAULT_PERSONALIZATION,
  addMemory,
  editMemory,
  formatUpdatedShort,
  groupMemories,
  personalizationPatch,
  removeMemory,
  savePersonalization,
  sendMemoryCommand,
} from "./personalization";

const SAVED: PersonalizationDto = {
  displayRole: "Contract lawyer",
  nickname: "",
  workType: "",
  stylePreferences: "Be concise.",
  memoryEnabled: true,
  memoryPaused: false,
  referencePastChatsEnabled: true,
  sensitiveTopicsEnabled: false,
  preferencesJson: {},
  updatedAt: "2026-11-28T08:30:00.000Z",
};

const MEMORY: MemoryDto = {
  id: "0193b5c2-0000-7000-8000-000000000101",
  section: "you",
  slug: "preferences",
  title: "Preferences",
  summary: "Prefers Bahasa Indonesia summaries",
  source: "manual",
  content: "Prefers Bahasa Indonesia summaries",
  pinned: true,
  isSensitive: false,
  createdAt: "2026-11-28T08:30:00.000Z",
  updatedAt: "2026-11-15T08:30:00.000Z",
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

  test("groups memories into You/Topics/Areas/People/Projects and supports edit & NL command", async () => {
    const projCard: MemoryDto = {
      ...MEMORY,
      id: "0193b5c2-0000-7000-8000-000000000102",
      section: "projects",
      projectId: "0193b5c2-0000-7000-8000-000000000201",
      projectName: "Vixbonded-Plan",
      slug: "architecture-decisions",
      title: "Architecture Decisions",
      summary: "Multi-tenant Rust + Postgres 18",
    };
    const personCard: MemoryDto = {
      ...MEMORY,
      id: "0193b5c2-0000-7000-8000-000000000103",
      section: "people",
      slug: "pak-budi",
      title: "Pak Budi",
      summary: "Dashboard stakeholder",
    };
    const grouped = groupMemories([MEMORY, projCard, personCard]);
    expect(grouped.bySection.you).toHaveLength(1);
    expect(grouped.bySection.people).toHaveLength(1);
    expect(grouped.projects[0]?.projectName).toBe("Vixbonded-Plan");
    expect(formatUpdatedShort("2026-11-15T08:30:00.000Z")).toBe("Updated Nov 15");

    const { api, seen } = mockApi((req) => {
      if (req.path.endsWith("/command")) {
        return json({ summary: "Updated Tools.", changes: [] });
      }
      return json({ ...MEMORY, title: "Updated Preferences" });
    });
    const edited = await editMemory(api, [MEMORY], MEMORY.id, { title: "Updated Preferences" });
    expect(edited[0]?.title).toBe("Updated Preferences");
    const cmd = await sendMemoryCommand(api, "Update Tools: use CubeSandbox KVM");
    expect(cmd?.summary).toBe("Updated Tools.");
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      `PATCH /v1/memories/${MEMORY.id}`,
      "POST /v1/memories/command",
    ]);

    const html = renderToStaticMarkup(
      createElement(MemoryStudioView, {
        api,
        enabled: true,
        onBack: () => undefined,
        initialItems: [MEMORY, projCard, personCard],
      }),
    );
    expect(html).toContain("RantAI&#x27;s memory");
    expect(html).toContain("Preferences");
    expect(html).toContain("Pak Budi");
    expect(html).toContain("Vixbonded-Plan");
    expect(html).toContain("Architecture Decisions");
    expect(html).toContain("Updated Nov 15");
    expect(html).toContain("Tell RantAI what to change");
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
