import { describe, expect, test } from "bun:test";
import type { McpPolicyDto, McpServerDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { ResourceSharePanel } from "../../components/ResourceSharePanel";
import { json, mockApi } from "../../lib/testing";
import { ToolsSection } from "../admin/sections/ToolsSection";
import { McpCatalogGrid } from "./McpCatalogGrid";
import { McpDelegationsSection } from "./McpDelegationsSection";
import { McpServerDetail } from "./McpServerDetail";
import { PipelineBuilder } from "./PipelineBuilder";
import { SchemaDiffView, diffJsonSchemas } from "./SchemaDiffView";
import { SchemaForm } from "./SchemaForm";
import {
  addStep,
  approveToolRequest,
  emptyPipelineDraft,
  moveStep,
  navigateExternalUrl,
  pipelineDraftError,
} from "./tools";

const noop = () => undefined;
const noopAsync = async () => undefined;

const SERVER: McpServerDto = {
  id: "0193b5c2-0000-7000-8000-00000000b001",
  name: "Linear",
  endpointUrl: "https://mcp.linear.app/mcp",
  credentialMode: "personal",
  isEnabled: true,
  canEdit: true,
  canManageAccess: true,
  lastSyncStatus: "ok",
  createdAt: "2026-11-28T08:30:00.000Z",
  tools: [
    {
      id: "t1",
      toolName: "create_issue",
      description: "Create a Linear issue",
      schemaSha256: "aaaaaaaaaaaaaaaa",
      approvedSchemaSha256: "aaaaaaaaaaaaaaaa",
      observedSchemaSha256: "bbbbbbbbbbbbbbbb",
      catalogState: "drift",
      lastSeenGeneration: 2,
      approvalPolicy: "ask",
      isDelegatedEnabled: false,
      pinnedParams: {},
      inputSchema: {
        type: "object",
        required: ["title"],
        properties: {
          title: { type: "string", description: "Issue title" },
          priority: { type: "integer", description: "1 to 4" },
          state: { type: "string", enum: ["todo", "in_progress"] },
          urgent: { type: "boolean" },
        },
      },
    },
  ],
};

describe("Tools hardening & anti-slop regressions", () => {
  test("diffJsonSchemas detects added, removed, and changed properties", () => {
    const approved = {
      type: "object",
      required: ["title"],
      properties: {
        title: { type: "string" },
        legacy: { type: "boolean" },
      },
    };
    const observed = {
      type: "object",
      required: ["title", "teamId"],
      properties: {
        title: { type: "number" },
        teamId: { type: "string" },
      },
    };
    const entries = diffJsonSchemas(approved, observed);
    expect(entries.map((e) => [e.field, e.kind])).toEqual([
      ["legacy", "removed"],
      ["teamId", "added"],
      ["title", "changed"],
    ]);

    const html = renderToStaticMarkup(
      <SchemaDiffView approvedSchema={approved} observedSchema={observed} />,
    );
    expect(html).toContain("teamId");
    expect(html).toContain("legacy");
    expect(html).toContain("title");
  });

  test("SchemaForm renders typed inputs without raw select and supports JSON fallback", () => {
    const html = renderToStaticMarkup(
      <SchemaForm
        schema={SERVER.tools[0]?.inputSchema}
        valueText='{"title":"Ship"}'
        onChangeText={noop}
      />,
    );
    expect(html).toContain("title *");
    expect(html).toContain('type="number"');
    expect(html).toContain('role="switch"');
    expect(html).not.toContain("<select");
    expect(html).toContain("JSON view");
  });

  test("McpServerDetail renders 4 focused tabs and bulk/drift controls", () => {
    const { api } = mockApi(() => json({ data: [] }));
    const html = renderToStaticMarkup(
      <McpServerDetail
        api={api}
        server={SERVER}
        busy={false}
        syncing={false}
        onBack={noop}
        onSync={noop}
        onToggleServer={noop}
        onToggleTool={noop}
        onPolicy={noop}
        onBulkPolicy={noopAsync}
        onToolUpdated={noop}
        onDelete={noop}
        onChanged={noop}
      />,
    );
    expect(html).toContain(">Tools (1)<");
    expect(html).toContain(">Authentication<");
    expect(html).toContain(">Access<");
    expect(html).toContain(">Settings<");
    expect(html).toContain("Review drift");
    expect(html).toContain("1 schema drift");
  });

  test("ResourceSharePanel uses defined classes and zero raw native selects", () => {
    const html = renderToStaticMarkup(
      <ResourceSharePanel
        description="Workspace access rules"
        canManageAccess
        loadGrants={async () => ({ tenantId: "t1", data: [] })}
        loadDirectory={async () => ({ data: [] })}
        upsertGrant={noopAsync}
        deleteGrant={noopAsync}
      />,
    );
    expect(html).not.toContain("<select");
    expect(html).not.toContain("pw-note");
    expect(html).not.toContain("pw-share");
    expect(html).toContain("rshare");
  });

  test("PipelineBuilder renders SelectMenu, reorder controls, and mapping chips with zero native select", () => {
    const html = renderToStaticMarkup(
      <PipelineBuilder
        busy={false}
        servers={[SERVER]}
        kbs={[]}
        onSave={async () => true}
        onCancel={noop}
      />,
    );
    expect(html).not.toContain("<select");
    expect(html).toContain("Move step 1 up");
    expect(html).toContain("Insert {{input}}");

    let draft = emptyPipelineDraft();
    expect(pipelineDraftError(draft)).toBe("Enter a pipeline name.");
    draft = addStep({ ...draft, name: "Triage" });
    const reordered = moveStep(draft, 1, -1);
    expect(reordered.steps[0]?.name).toBe("Step 2");
    expect(reordered.steps[1]?.name).toBe("Step 1");
  });

  test("navigateExternalUrl blocks javascript: and data: schemes", () => {
    expect(navigateExternalUrl("javascript:alert(1)")).toBe(false);
    expect(navigateExternalUrl("data:text/html,<h1>x</h1>")).toBe(false);
    expect(navigateExternalUrl("not-a-url")).toBe(false);
  });

  test("Admin ToolsSection uses semantic h2 headings, SPA button, and zero undefined classes", () => {
    const { api } = mockApi(() => json({ data: [] }));
    const policy: McpPolicyDto = {
      allowPersonalServers: true,
      requireApprovalForWrites: true,
      allowSharedDelegation: false,
      allowedOrigins: ["https://mcp.linear.app"],
      disabledCatalogIds: [],
      canManagePolicy: true,
    };
    const html = renderToStaticMarkup(
      <ToolsSection
        api={api}
        initialPolicy={policy}
        initialServers={[SERVER]}
        initialCatalog={[]}
        onOpenTools={noop}
      />,
    );
    expect(html).toContain("<h2");
    expect(html).toContain("Open Tools");
    expect(html).not.toContain('href="/tools"');
    expect(html).not.toContain("adm-btn");
    expect(html).not.toContain("adm-table");
    expect(html).not.toContain("adm-row");
  });

  test("approveToolRequest with execute:true sends execute:true and returns executed invocation", async () => {
    const executed = {
      id: "0193b5c2-0000-7000-8000-00000000d002",
      decision: "approved",
      executionState: "completed",
      output: { ok: true },
    };
    const { api, seen } = mockApi(() => json(executed));
    const res = await approveToolRequest(
      api,
      {
        serverId: SERVER.id,
        serverName: "Linear",
        toolName: "create_issue",
        toolSchemaSha256: "aaaaaaaaaaaaaaaa",
        resourceVersion: 1,
        invocationId: executed.id,
        securityRevision: 3,
        args: { title: "Fix" },
      },
      { execute: true },
    );
    expect(res?.executionState).toBe("completed");
    expect(seen[0]?.body).toEqual({
      decision: "approved",
      execute: true,
      expectedRevision: 3,
    });
  });

  test("McpDelegationsSection and McpCatalogGrid surface Wave A capabilities cleanly", () => {
    const { api } = mockApi(() => json({ data: [] }));
    const delHtml = renderToStaticMarkup(
      <McpDelegationsSection
        api={api}
        server={{ ...SERVER, credentialMode: "shared_individual" }}
      />,
    );
    expect(delHtml).toContain("Shared credential delegations");
    expect(delHtml).toContain("Grant delegation");
    expect(delHtml).not.toContain("<select");

    const catHtml = renderToStaticMarkup(
      <McpCatalogGrid
        connectingId={null}
        busy={false}
        onConnect={noop}
        items={[
          {
            id: "linear",
            name: "Linear",
            description: "Issues",
            endpointUrl: "https://mcp.linear.app/mcp",
            authMode: "oauth2",
            authHint: "OAuth",
            glyph: "auto",
            enabledByAdmin: true,
            connectionStatus: "not_connected",
            toolCount: 0,
            authCapabilities: ["oauth_dcr"],
            supportsOneClickOauth: true,
          },
          {
            id: "github",
            name: "GitHub",
            description: "Repos",
            endpointUrl: "https://api.githubcopilot.com/mcp/",
            authMode: "oauth2",
            authHint: "PAT or OAuth app",
            glyph: "workflow",
            enabledByAdmin: true,
            connectionStatus: "not_connected",
            toolCount: 0,
            authCapabilities: ["oauth_app", "bearer_token"],
            supportsOneClickOauth: false,
          },
        ]}
      />,
    );
    expect(catHtml).toContain("One-click OAuth");
    expect(catHtml).toContain("Token / OAuth");
  });
});
