import { describe, expect, test } from "bun:test";
import { checkAccess } from "./accessCheck";
import { SAMPLE_AUDIT, auditTime, filterAudit } from "./audit";
import { adminSections } from "./sections";

describe("admin sections", () => {
  test("has seven sections and names the last one by edition", () => {
    expect(adminSections("cloud")).toHaveLength(7);
    expect(adminSections("cloud").at(-1)?.label).toBe("Billing");
    expect(adminSections("onprem").at(-1)?.label).toBe("Models & Infra");
  });
});

describe("check access dry run", () => {
  test("allows when every layer passes", () => {
    const r = checkAccess("dina", "tools.docusign");
    expect(r.allowed).toBe(true);
    expect(r.steps.map((s) => s.layer)).toEqual(["Workspace", "Organization", "Role", "Team"]);
  });

  test("stops at the first layer that says no", () => {
    const team = checkAccess("budi", "tools.docusign");
    expect(team.allowed).toBe(false);
    expect(team.steps.at(-1)).toEqual({
      layer: "Team",
      detail: "Only granted to Legal",
      passed: false,
    });

    const org = checkAccess("shiro", "prisms.share");
    expect(org.allowed).toBe(false);
    expect(org.steps).toHaveLength(2);

    const role = checkAccess("dina", "agents.create");
    expect(role.steps.at(-1)?.layer).toBe("Role");
  });

  test("unknown inputs are denied without steps", () => {
    expect(checkAccess("nobody", "chat")).toEqual({
      allowed: false,
      summary: "Pick a person and a feature to check.",
      steps: [],
    });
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
