import { describe, expect, test } from "bun:test";
import { SAMPLE_AUDIT, auditTime, filterAudit } from "./audit";
import { adminSections } from "./sections";

describe("admin sections", () => {
  test("has nine sections including Agents, Knowledge, and Tools & MCP and names the last one by edition", () => {
    const cloud = adminSections("cloud");
    expect(cloud).toHaveLength(9);
    expect(cloud.map((s) => s.id)).toContain("agents");
    expect(cloud.map((s) => s.id)).toContain("knowledge");
    expect(cloud.map((s) => s.id)).toContain("tools");
    expect(cloud.at(-1)?.label).toBe("Billing");
    expect(adminSections("onprem").at(-1)?.label).toBe("Models & Infra");
  });
});

describe("audit log filter", () => {
  test("filters by category and free text", () => {
    expect(filterAudit(SAMPLE_AUDIT, { query: "", category: "all" })).toHaveLength(
      SAMPLE_AUDIT.length,
    );
    expect(filterAudit(SAMPLE_AUDIT, { query: "", category: "sign-in" }).map((e) => e.id)).toEqual([
      "e3",
      "e2",
    ]);
    expect(
      filterAudit(SAMPLE_AUDIT, { query: "docusign", category: "all" }).map((e) => e.id),
    ).toEqual(["e5", "e4"]);
    expect(
      filterAudit(SAMPLE_AUDIT, { query: "docusign", category: "tools" }).map((e) => e.id),
    ).toEqual(["e5"]);
    expect(filterAudit(SAMPLE_AUDIT, { query: "zzz", category: "all" })).toEqual([]);
  });

  test("formats times in UTC", () => {
    expect(auditTime("2026-11-28T16:04:12.000Z")).toBe("16:04:12 UTC");
    expect(auditTime("not a date")).toBe("not a date");
  });
});
