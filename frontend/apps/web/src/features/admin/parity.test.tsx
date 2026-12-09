import { describe, expect, test } from "bun:test";
import type { CapabilitiesResponse, MeProfileDto, UsageSummaryDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { accessCheckRequest, decisionCopy, runAccessCheck } from "./accessCheck";
import { adminGate, orgInitials, usageCsv } from "./gate";
import { AgentsSection } from "./sections/AgentsSection";
import { ErasureCard, erasureConfirmed } from "./sections/ErasureCard";
import { inviteRequest } from "./sections/InviteForm";
import { KnowledgeSection } from "./sections/KnowledgeSection";
import { SsoSection, ssoRequest } from "./sections/SsoSection";
import { ToolsSection } from "./sections/ToolsSection";

const TENANT = "0193b5c2-0000-7000-8000-0000000000t1";
const USER = "0193b5c2-0000-7000-8000-0000000000u1";

function caps(permissions: string[]): CapabilitiesResponse {
  return {
    authzEpoch: 1,
    features: { admin: true },
    permissions,
    tenantId: TENANT,
    userId: USER,
  } as CapabilitiesResponse;
}

const ME = { isAdmin: false, tenantName: "Acme Corp" } as MeProfileDto;

describe("admin gate", () => {
  test("loading never shows sections; non-admins and 403s are denied", () => {
    expect(adminGate({ kind: "loading" }, null)).toBe("loading");
    expect(adminGate({ kind: "ready", data: caps(["chat.use"]) }, ME)).toBe("denied");
    expect(adminGate({ kind: "ready", data: caps(["users.read"]) }, ME)).toBe("ok");
    expect(adminGate({ kind: "ready", data: caps(["*"]) }, ME)).toBe("ok");
    expect(adminGate({ kind: "ready", data: caps([]) }, { ...ME, isAdmin: true })).toBe("ok");
    expect(adminGate({ kind: "error", reason: "forbidden", message: "" }, null)).toBe("denied");
    expect(adminGate({ kind: "error", reason: "offline", message: "" }, null)).toBe("error");
  });

  test("org initials come from the real tenant name", () => {
    expect(orgInitials("Acme Corp")).toBe("AC");
    expect(orgInitials("rantai")).toBe("RA");
  });
});

describe("overview export", () => {
  test("CSV has day, model and total rows with USD cost", () => {
    const summary: UsageSummaryDto = {
      scope: "workspace",
      windowDays: 30,
      totalRequests: 3,
      totalInputTokens: 30,
      totalOutputTokens: 6,
      totalCostMicroUsd: 1_500_000,
      byDay: [
        {
          day: "2026-11-27",
          requests: 3,
          inputTokens: 30,
          outputTokens: 6,
          costMicroUsd: 1_500_000,
        },
      ],
      byModel: [
        { model: "a,b", requests: 3, inputTokens: 30, outputTokens: 6, costMicroUsd: 1_500_000 },
      ],
    };
    expect(usageCsv(summary).split("\n")).toEqual([
      "section,key,requests,input_tokens,output_tokens,cost_usd",
      "day,2026-11-27,3,30,6,1.5000",
      'model,"a,b",3,30,6,1.5000',
      "total,30d,3,30,6,1.5000",
      "",
    ]);
  });
});

describe("invite people", () => {
  test("validates, then POSTs /v1/admin/users/invite", async () => {
    expect(inviteRequest("nope", "", "")).toEqual({
      ok: false,
      message: "Enter a valid email address.",
    });
    const parsed = inviteRequest(" Dina@Acme.co ", "", "member");
    expect(parsed).toEqual({
      ok: true,
      body: { email: "dina@acme.co", displayName: "dina", roleSlug: "member" },
    });
    const { api, seen } = mockApi((req) =>
      json({ ...(req.body as object), userId: USER, status: "invited" }, 201),
    );
    if (!parsed.ok) throw new Error("unreachable");
    const user = await api.inviteAdminUser(parsed.body);
    expect(seen[0]?.method).toBe("POST");
    expect(seen[0]?.path).toBe("/v1/admin/users/invite");
    expect(seen[0]?.body).toEqual(parsed.body);
    expect(user.status).toBe("invited");
  });
});

describe("access check simulator", () => {
  const draft = {
    userId: USER,
    featureKey: "admin",
    permission: "users.read",
    resourceKind: "tenant",
    resourceId: TENANT,
    requiredLevel: "admin" as const,
    targetOrgUnitId: "",
  };

  test("posts the 5-layer request and reports the server's decision", async () => {
    const parsed = accessCheckRequest(draft);
    if (!parsed.ok) throw new Error("unreachable");
    expect(parsed.body).not.toHaveProperty("targetOrgUnitId");
    const { api, seen } = mockApi(() => json({ allowed: false, decision: "deny_not_found" }));
    const out = await runAccessCheck(api, parsed.body);
    expect(seen[0]?.path).toBe("/v1/admin/access-check");
    expect(seen[0]?.body).toEqual({
      userId: USER,
      featureKey: "admin",
      permission: "users.read",
      resourceKind: "tenant",
      resourceId: TENANT,
      requiredLevel: "admin",
    });
    expect(decisionCopy(out.decision).title).toBe("Denied · not found");
    expect(decisionCopy("allow").tone).toBe("success");
    expect(decisionCopy("deny_forbidden").title).toBe("Denied · forbidden");
  });

  test("an incomplete form never reaches the server", () => {
    expect(accessCheckRequest({ ...draft, permission: " " })).toEqual({
      ok: false,
      message: "Enter the permission to check.",
    });
    expect(accessCheckRequest({ ...draft, userId: "" }).ok).toBe(false);
  });
});

describe("sso", () => {
  test("Add provider POSTs /v1/admin/sso and the card shows the generated TXT token", async () => {
    const parsed = ssoRequest({
      kind: "oidc",
      displayName: "Entra",
      issuerUrl: "https://login.example/v2.0",
      clientId: "abc",
      domain: "Acme.co",
    });
    if (!parsed.ok) throw new Error("unreachable");
    expect(parsed.body.pendingDomain).toBe("acme.co");
    expect(ssoRequest({ ...parsed.body, domain: "", issuerUrl: "http://x" }).ok).toBe(false);
    const created = {
      id: "idp-1",
      kind: "oidc",
      displayName: "Entra",
      issuerUrl: "https://login.example/v2.0",
      clientId: "abc",
      isEnabled: true,
      verifiedDomains: [],
      pendingDomain: "acme.co",
      dnsTxtToken: "rantai-verify=0193b5c2",
      createdAt: "2026-11-28T08:00:00.000Z",
    };
    const { api, seen } = mockApi(() => json(created, 201));
    await api.createAdminSso(parsed.body);
    expect(seen[0]?.path).toBe("/v1/admin/sso");
    expect(seen[0]?.body).toEqual(parsed.body);

    const html = renderToStaticMarkup(<SsoSection api={api} initialProviders={[created]} />);
    expect(html).toContain("rantai-verify=0193b5c2");
    expect(html).toContain("acme.co (pending)");
    expect(html).not.toContain("Microsoft Entra ID</b>");
    expect(html).not.toContain("7f3c9a1e52b84d06");
  });
});

describe("tenant erasure", () => {
  test("needs the typed org name, then POSTs /v1/admin/erasure with the reason", async () => {
    expect(erasureConfirmed("acme corp", "Acme Corp")).toBe(false);
    expect(erasureConfirmed(" Acme Corp ", "Acme Corp")).toBe(true);
    expect(erasureConfirmed("", "")).toBe(false);
    const { api, seen } = mockApi(() =>
      json({ state: "pending", requestedAt: "2026-11-28T08:00:00.000Z" }, 202),
    );
    expect((await api.requestTenantErasure("closing account")).state).toBe("pending");
    expect(seen[0]?.path).toBe("/v1/admin/erasure");
    expect(seen[0]?.body).toEqual({ reason: "closing account" });
    const html = renderToStaticMarkup(<ErasureCard api={api} orgName="Acme Corp" />);
    expect(html).toContain("Request tenant erasure");
  });

  test("a refused erasure surfaces as an error", async () => {
    const { api } = mockApi(() => errorEnvelope(403, "forbidden", "no"));
    await expect(api.requestTenantErasure()).rejects.toThrow();
  });
});

describe("admin tools governance", () => {
  test("renders live MCP policy and connected servers instead of static fixtures", () => {
    const { api } = mockApi(() => json({}));
    const html = renderToStaticMarkup(
      <ToolsSection
        api={api}
        initialPolicy={{
          allowPersonalServers: false,
          requireApprovalForWrites: true,
          allowSharedDelegation: true,
          allowedOrigins: ["https://mcp.linear.app"],
          disabledCatalogIds: ["stripe"],
          canManagePolicy: true,
        }}
        initialCatalog={[
          {
            id: "linear",
            name: "Linear",
            description: "Issues",
            endpointUrl: "https://mcp.linear.app/mcp",
            authMode: "oauth2",
            authHint: "",
            glyph: "auto",
            enabledByAdmin: true,
            connectionStatus: "not_connected",
            toolCount: 0,
          },
        ]}
        initialServers={[
          {
            id: "srv-1",
            name: "Production GitHub",
            endpointUrl: "https://api.githubcopilot.com/mcp/",
            credentialMode: "tenant_service",
            isEnabled: true,
            createdAt: "2026-12-01T00:00:00Z",
            tools: [],
          },
        ]}
      />,
    );
    expect(html).toContain("Production GitHub");
    expect(html).toContain('role="tablist"');
    for (const tab of [">Servers<", ">Policy<", ">Approvals<", ">Pipelines<"]) {
      expect(html).toContain(tab);
    }
    expect(html).toContain("Add custom server");
    expect(html).toContain("Connect");
    expect(html).not.toContain("Finance ERP");
    expect(html).not.toContain("DocuSign");

    const policyHtml = renderToStaticMarkup(
      <ToolsSection
        api={api}
        initialTab="policy"
        initialPolicy={{
          allowPersonalServers: false,
          requireApprovalForWrites: true,
          allowSharedDelegation: true,
          allowedOrigins: ["https://mcp.linear.app"],
          disabledCatalogIds: [],
          canManagePolicy: true,
        }}
        initialServers={[]}
        initialCatalog={[]}
      />,
    );
    expect(policyHtml).toContain("https://mcp.linear.app");
    expect(policyHtml).toContain("Ask before acting");

    const agentsHtml = renderToStaticMarkup(
      <AgentsSection api={api} onOpenChat={() => undefined} />,
    );
    expect(agentsHtml).toContain(">Agents<");
    expect(agentsHtml).toContain("New agent");
    // Embedded: the console's PageHead is the only page title, no inner duplicate.
    expect(agentsHtml.match(/<h1/g)).toHaveLength(1);
    expect(agentsHtml).not.toContain("ag-title");

    const kbHtml = renderToStaticMarkup(
      <KnowledgeSection api={api} onOpenChat={() => undefined} />,
    );
    expect(kbHtml).toContain(">Knowledge<");
    expect(kbHtml).toContain("New knowledge base");
    expect(kbHtml.match(/<h1/g)).toHaveLength(1);
    expect(kbHtml).not.toContain("kb-page__title");
  });
});
