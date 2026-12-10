import { describe, expect, test } from "bun:test";
import { SAMPLE_AUDIT, auditTime, filterAudit } from "./audit";
import { adminSections } from "./sections";

describe("admin sections", () => {
  test("eleven sections; the billing entry is named by edition", () => {
    const cloud = adminSections("cloud");
    expect(cloud).toHaveLength(11);
    expect(cloud.find((s) => s.id === "billing")?.label).toBe("Billing");
    expect(adminSections("onprem").find((s) => s.id === "billing")?.label).toBe("Models & Infra");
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
