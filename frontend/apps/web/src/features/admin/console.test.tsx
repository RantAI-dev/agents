import { describe, expect, test } from "bun:test";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import type { AdminUserRow, McpPolicyDto, WorkspaceFeaturesDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { inTestRouter } from "../../lib/testRouter";
import { json, mockApi } from "../../lib/testing";
import { MEMBER_ACCESS_PRESETS, memberAccessMode, presetPatch } from "./memberAccess";
import { filterPeople, roleName, statusBadge } from "./people";
import { groupPermissions, slugFromName } from "./roles";
import { adminSearch, adminSections, groupSections, isWideSection } from "./sections";
import { ToolsSection } from "./sections/ToolsSection";
import { WorkspaceSection } from "./sections/WorkspaceSection";

const FEATURES: WorkspaceFeaturesDto = {
  allowMemberAgentsPage: true,
  allowMemberToolsPage: true,
  allowMemberKnowledgePage: true,
  allowMemberPrismsPage: true,
  isAdmin: true,
  canAccessAgentsPage: true,
  canAccessToolsPage: true,
  canAccessKnowledgePage: true,
  canAccessPrismsPage: true,
};

const POLICY: McpPolicyDto = {
  allowPersonalServers: true,
  requireApprovalForWrites: true,
  allowSharedDelegation: false,
  allowedOrigins: [],
  disabledCatalogIds: [],
  canManagePolicy: true,
};

describe("admin sidebar", () => {
  test("groups and orders sections as Organization, Access, Resources", () => {
    const grouped = groupSections(adminSections("cloud")).map(([group, items]) => [
      group,
      items.map((s) => s.label),
    ]);
    expect(grouped).toEqual([
      ["Organization", ["Overview", "General", "AI policy", "Billing", "Audit log"]],
      ["Access", ["People & teams", "Roles & permissions", "Single sign-on"]],
      ["Resources", ["Agents", "Knowledge", "Tools & MCP"]],
    ]);
    expect(adminSections("cloud").find((s) => s.id === "general")?.icon).toBe("settings");
  });

  test("?section= accepts known ids only, so bad links land on Overview", () => {
    expect(adminSearch({ section: "general" })).toEqual({ section: "general" });
    expect(adminSearch({ section: "workspace" })).toEqual({ section: "general" });
    expect(adminSearch({ section: "nope" })).toEqual({});
    expect(adminSearch({ section: 3 })).toEqual({});
    expect(adminSearch({})).toEqual({});
  });

  test("tables and embedded views get the wide frame, settings pages the narrow one", () => {
    expect(isWideSection("agents")).toBe(true);
    expect(isWideSection("tools")).toBe(true);
    expect(isWideSection("general")).toBe(false);
    expect(isWideSection("overview")).toBe(false);
  });
});

describe("member access mode", () => {
  test("derives presets from the four flags and calls any other mix Hybrid", () => {
    expect(memberAccessMode(MEMBER_ACCESS_PRESETS["chat-only"])).toBe("chat-only");
    expect(memberAccessMode(MEMBER_ACCESS_PRESETS["self-serve"])).toBe("self-serve");
    expect(
      memberAccessMode({ ...MEMBER_ACCESS_PRESETS["chat-only"], allowMemberKnowledgePage: true }),
    ).toBe("hybrid");
    expect(
      memberAccessMode({ ...MEMBER_ACCESS_PRESETS["self-serve"], allowMemberPrismsPage: false }),
    ).toBe("hybrid");
    expect(
      memberAccessMode({ ...MEMBER_ACCESS_PRESETS["chat-only"], allowMemberPrismsPage: false }),
    ).toBe("hybrid");
  });

  test("a preset is one PATCH carrying all four flags; Hybrid and a no-op send nothing", async () => {
    const body = presetPatch("chat-only", MEMBER_ACCESS_PRESETS["self-serve"]);
    expect(body).toEqual({
      allowMemberAgentsPage: false,
      allowMemberToolsPage: false,
      allowMemberKnowledgePage: false,
      allowMemberPrismsPage: true,
    });
    const { api, seen } = mockApi((req) => json({ ...FEATURES, ...(req.body as object) }));
    if (!body) throw new Error("unreachable");
    await api.updateAdminWorkspaceFeatures(body);
    expect(seen).toHaveLength(1);
    expect(seen[0]?.method).toBe("PATCH");
    expect(seen[0]?.path).toBe("/v1/admin/workspace-features");
    expect(Object.keys(seen[0]?.body as object).sort()).toEqual([
      "allowMemberAgentsPage",
      "allowMemberKnowledgePage",
      "allowMemberPrismsPage",
      "allowMemberToolsPage",
    ]);

    expect(presetPatch("hybrid", MEMBER_ACCESS_PRESETS["self-serve"])).toBeNull();
    expect(presetPatch("self-serve", MEMBER_ACCESS_PRESETS["self-serve"])).toBeNull();
    // Positive control: from a mixed state, Self-serve does produce a body.
    expect(
      presetPatch("self-serve", {
        ...MEMBER_ACCESS_PRESETS["self-serve"],
        allowMemberToolsPage: false,
      }),
    ).toEqual(MEMBER_ACCESS_PRESETS["self-serve"]);
  });

  test("Workspace renders the mode, four page switches and the danger zone", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <WorkspaceSection
        api={api}
        orgName="Acme Corp"
        initialFeatures={{ ...FEATURES, ...MEMBER_ACCESS_PRESETS["chat-only"] }}
      />,
    );
    expect(html).toContain("Member access");
    expect(html).toContain("Admins always see every page.");
    expect(html.match(/role="switch"/g)).toHaveLength(4);
    for (const label of ["Agents &amp; builder", "Tools &amp; MCP", "Knowledge", "Creations"]) {
      expect(html).toContain(label);
    }
    expect(html).toMatch(/checked="" value="chat-only"/);
    // Hybrid is shown but not pickable while a preset is in force.
    expect(html).toMatch(/disabled="" name="[^"]+" value="hybrid"/);
    expect(html).toContain("Danger zone");
    expect(html).toContain("Request tenant erasure");
    expect(html).not.toContain("rule-grid");
  });
});

describe("Tools & MCP", () => {
  const render = (features: WorkspaceFeaturesDto) => {
    const { api } = mockApi(() => json({ data: [] }));
    return renderToStaticMarkup(
      inTestRouter(
        <ToolsSection
          api={api}
          initialTab="policy"
          initialPolicy={POLICY}
          initialServers={[]}
          initialCatalog={[]}
          initialFeatures={features}
          onOpenTools={() => undefined}
        />,
      ),
    );
  };

  test("no longer renders member page access", () => {
    const html = render(FEATURES);
    expect(html).not.toContain("Member access");
    expect(html).not.toContain("Member workspace access");
    expect(html).not.toContain("Agents &amp; builder");
    expect(html).not.toContain("Chat &amp; Creations only");
  });

  test("flags rules that do nothing while members can't open Tools, with a link to fix it", () => {
    const off = render({ ...FEATURES, allowMemberToolsPage: false });
    expect(off.match(/No effect while members can(?:&#x27;|')t open Tools/g)).toHaveLength(2);
    expect(off).toContain('href="/admin?section=general"');
    expect(off).toContain("Change in General");
    // Positive control: same render with the Tools page on shows the rules but no note.
    const on = render(FEATURES);
    expect(on).toContain("Personal tools");
    expect(on).toContain("Shared sign-ins");
    expect(on).not.toContain("No effect while members");
    expect(on).not.toContain("section=general");
  });

  test("has one primary action at most and a quiet link to the workspace page", () => {
    const html = render(FEATURES);
    expect(html.match(/rai-btn--primary/g) ?? []).toHaveLength(0);
    expect(html).toContain("Open in workspace");
  });
});

describe("people and roles", () => {
  test("role names resolve from the roles list, else humanize the slug", () => {
    expect(roleName("admin", [{ slug: "admin", name: "Organization admin" }])).toBe(
      "Organization admin",
    );
    expect(roleName("contract-reviewer", [])).toBe("Contract reviewer");
    expect(statusBadge("invited")).toEqual({ label: "Invited", tone: "accent" });
    expect(statusBadge("active").label).toBe("Active");
  });

  test("search matches name or email", () => {
    const person = (userId: string, displayName: string, email: string): AdminUserRow => ({
      authzEpoch: 1,
      userId,
      displayName,
      email,
      roleSlug: "member",
      status: "active",
    });
    const rows = [person("1", "Dina", "dina@acme.co"), person("2", "Ravi", "ravi@acme.co")];
    expect(filterPeople(rows, "RAVI").map((r) => r.userId)).toEqual(["2"]);
    expect(filterPeople(rows, "acme").map((r) => r.userId)).toEqual(["1", "2"]);
    expect(filterPeople(rows, "  ")).toHaveLength(2);
  });

  test("permissions group by prefix and role ids derive from names", () => {
    expect(groupPermissions(["users.write", "chat.use", "users.read", "admin"])).toEqual([
      ["admin", ["admin"]],
      ["chat", ["chat.use"]],
      ["users", ["users.read", "users.write"]],
    ]);
    expect(slugFromName("Contract Reviewer")).toBe("contract-reviewer");
    expect(slugFromName("  ")).toBe("");
    expect(slugFromName("2nd line")).toBe("role-2nd-line");
  });
});

describe("no native selects", () => {
  // Native <select> popups ignore the app theme; every picker is @rantai/ui SelectMenu.
  const src = join(import.meta.dir, "..", "..");
  const files = (dir: string): string[] =>
    readdirSync(dir).flatMap((name) => {
      const path = join(dir, name);
      if (statSync(path).isDirectory()) return files(path);
      return /\.tsx$/.test(name) && !/\.test\.tsx$/.test(name) ? [path] : [];
    });

  test("no web source file renders a <select> element", () => {
    const all = files(src);
    expect(all.length).toBeGreaterThan(50);
    const offenders = all.filter((f) => /<select[\s>]/.test(readFileSync(f, "utf8")));
    expect(offenders).toEqual([]);
  });
});
