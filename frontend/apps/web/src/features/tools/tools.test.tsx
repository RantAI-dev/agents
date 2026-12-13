import { describe, expect, test } from "bun:test";
import type { McpApprovalDto, McpServerDto, PipelineDto, PipelineRunDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { ApprovalDrawer, ApprovalRows, PendingInvocationList } from "./ApprovalsPanel";
import { McpCatalogGrid } from "./McpCatalogGrid";
import { ServerCard } from "./McpServersPanel";
import { PipelineCard } from "./PipelinesPanel";
import { TOOLS_TABS, tabAfter } from "./ToolsView";
import {
  EMPTY_SERVER_DRAFT,
  MAX_STEPS,
  addStep,
  approvalState,
  approveAndResumePipelineRun,
  approveToolRequest,
  connectServer,
  denyToolRequest,
  disconnectServer,
  emptyPipelineDraft,
  filterServers,
  mintAndVerify,
  pipelineSteps,
  removePipeline,
  runTone,
  savePipeline,
  serverRequest,
  setServerEnabled,
  setToolDelegated,
  setToolPolicy,
  startRun,
  updatePipelineDef,
} from "./tools";

const SHA = "9f2c4be1a7d3f0c85e61b2a94d7c3e10f5a8b6d2c4e9f1a3b5c7d9e0f2a4b6c8";
const TOOL = {
  id: "0193b5c2-0000-7000-8000-00000000b101",
  toolName: "search_issues",
  description: "Find Linear issues",
  schemaSha256: SHA,
  approvedSchemaSha256: SHA,
  observedSchemaSha256: SHA,
  catalogState: "active",
  lastSeenGeneration: 1,
  approvalPolicy: "ask",
  isDelegatedEnabled: false,
  pinnedParams: {},
};
const SERVER: McpServerDto = {
  id: "0193b5c2-0000-7000-8000-00000000b001",
  name: "Linear",
  endpointUrl: "https://mcp.linear.app/mcp",
  credentialMode: "tenant_service",
  isEnabled: true,
  createdAt: "2026-11-28T08:30:00.000Z",
  tools: [TOOL],
};
const noop = () => undefined;

describe("MCP servers", () => {
  test("connect posts name, URL, credential mode and the optional tool", async () => {
    const { api, seen } = mockApi(() => json(SERVER, 201));
    const draft = {
      ...EMPTY_SERVER_DRAFT,
      name: " Linear ",
      endpointUrl: "https://mcp.linear.app/mcp",
      credentialMode: "tenant_service" as const,
      toolName: "search_issues",
      toolDescription: "Find Linear issues",
    };
    expect(await connectServer(api, [], draft)).toEqual([SERVER]);
    expect(seen[0]?.body).toEqual({
      name: "Linear",
      endpointUrl: "https://mcp.linear.app/mcp",
      credentialMode: "tenant_service",
      tools: [{ toolName: "search_issues", description: "Find Linear issues" }],
    });
  });

  test("an invalid endpoint is rejected before any request", async () => {
    const { api, seen } = mockApi(() => json(SERVER, 201));
    expect(serverRequest({ ...EMPTY_SERVER_DRAFT, name: "x", endpointUrl: "ftp://x" })).toBeNull();
    expect(await connectServer(api, [], { ...EMPTY_SERVER_DRAFT, name: "x" })).toBeNull();
    expect(seen).toHaveLength(0);
  });

  test("toggle server, toggle delegated tool, and delete hit the right endpoints", async () => {
    const off = { ...SERVER, isEnabled: false };
    const delegated = { ...SERVER, tools: [{ ...TOOL, isDelegatedEnabled: true }] };
    let patch = 0;
    const { api, seen } = mockApi((req) => {
      if (req.method === "DELETE") return new Response(null, { status: 204 });
      patch += 1;
      return json(patch === 1 ? off : delegated);
    });
    expect(await setServerEnabled(api, [SERVER], SERVER.id, false)).toEqual([off]);
    expect(await setToolDelegated(api, [SERVER], SERVER.id, TOOL, true)).toEqual([delegated]);
    expect(await disconnectServer(api, [SERVER], SERVER.id)).toEqual([]);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ["PATCH", `/v1/mcp/servers/${SERVER.id}`, { isEnabled: false }],
      [
        "PATCH",
        `/v1/mcp/servers/${SERVER.id}`,
        { toolUpdates: [{ toolId: TOOL.id, isDelegatedEnabled: true }] },
      ],
      ["DELETE", `/v1/mcp/servers/${SERVER.id}`, null],
    ]);
  });

  test("server card shows switch, credential badge, mono endpoint and pinned tools", () => {
    const html = renderToStaticMarkup(
      <ServerCard
        server={SERVER}
        busy={false}
        onToggle={noop}
        onToggleTool={noop}
        onPolicy={noop}
        onDelete={noop}
      />,
    );
    expect(html).toContain('role="switch"');
    expect(html).toContain('aria-checked="true"');
    expect(html).toContain("Workspace service");
    expect(html).toContain('rai-mono">https://mcp.linear.app/mcp');
    expect(html).toContain("search_issues");
    expect(html).toContain("9f2c4be1a7d3…");
    expect(html).toContain('aria-label="Delegated approval for search_issues"');
    expect(html).toContain('aria-label="Delete Linear"');
    expect(html).toContain("Approval policy for search_issues");
    expect(html).toMatch(/checked="" value="ask"/);
    expect(html).not.toMatch(/checked="" value="automatic"/);
    for (const label of ["Automatic", "Ask", "Disabled"]) expect(html).toContain(label);
  });

  test("a policy change PATCHes toolUpdates with approvalPolicy", async () => {
    const auto = { ...SERVER, tools: [{ ...TOOL, approvalPolicy: "automatic" }] };
    const { api, seen } = mockApi(() => json(auto));
    expect(await setToolPolicy(api, [SERVER], SERVER.id, TOOL, "automatic")).toEqual([auto]);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      [
        "PATCH",
        `/v1/mcp/servers/${SERVER.id}`,
        { toolUpdates: [{ toolId: TOOL.id, approvalPolicy: "automatic" }] },
      ],
    ]);
  });

  test("search matches server name, endpoint and tool names", () => {
    const other = { ...SERVER, id: "s2", name: "GitHub", endpointUrl: "https://gh/mcp", tools: [] };
    expect(filterServers([SERVER, other], "").length).toBe(2);
    expect(filterServers([SERVER, other], "git").map((s) => s.name)).toEqual(["GitHub"]);
    expect(filterServers([SERVER, other], "SEARCH_ISS").map((s) => s.name)).toEqual(["Linear"]);
    expect(filterServers([SERVER, other], "nope")).toEqual([]);
  });
});

describe("approvals", () => {
  const NOW = 1_800_000_000;
  const base: McpApprovalDto = {
    approvalId: "0193b5c2-0000-7000-8000-00000000c001",
    serverId: SERVER.id,
    toolName: "search_issues",
    resourceVersion: 3,
    expiresAtUnix: NOW + 120,
    createdAt: "2026-11-28T08:30:00.000Z",
  };

  test("status is consumed, expired or active", () => {
    expect(approvalState(base, NOW)).toBe("active");
    expect(approvalState({ ...base, expiresAtUnix: NOW - 1 }, NOW)).toBe("expired");
    expect(approvalState({ ...base, consumedAt: "2026-11-28T08:31:00Z" }, NOW)).toBe("consumed");
  });

  test("lists tool, status pill, version and expiry", () => {
    const html = renderToStaticMarkup(
      <ApprovalRows
        nowUnix={NOW}
        approvals={[
          base,
          { ...base, approvalId: "c2", consumedAt: "2026-11-28T08:31:00Z" },
          { ...base, approvalId: "c3", expiresAtUnix: NOW - 5 },
        ]}
      />,
    );
    expect(html).toContain("Active");
    expect(html).toContain("Consumed");
    expect(html).toContain("Expired");
    expect(html).toContain("v3");
    expect(html).toContain("in 2m");
  });

  test("the approval drawer has no tamper switch", () => {
    const html = renderToStaticMarkup(
      <ApprovalDrawer
        api={mockApi(() => json({})).api}
        servers={[SERVER]}
        onDone={noop}
        onClose={noop}
      />,
    );
    expect(html).toContain("Approve a tool call");
    expect(html).toContain("Linear · search_issues");
    expect(html).not.toContain("should fail");
    expect(html).not.toContain('type="checkbox"');
  });

  test("mint binds the tool pin and args, then verifies the same approval", async () => {
    const { api, seen } = mockApi((req) =>
      req.path.endsWith("/verify")
        ? json({ verified: true })
        : json({ ...base, approvalId: base.approvalId }, 201),
    );
    const out = await mintAndVerify(api, {
      server: SERVER,
      tool: TOOL,
      args: { q: "x" },
      verifyArgs: { q: "x" },
      ttlSeconds: 120,
    });
    expect(out.verified).toBe(true);
    expect(seen.map((s) => s.path)).toEqual(["/v1/mcp/approvals", "/v1/mcp/approvals/verify"]);
    expect(seen[0]?.body).toEqual({
      serverId: SERVER.id,
      toolName: "search_issues",
      toolSchemaSha256: SHA,
      resourceVersion: 1,
      args: { q: "x" },
      ttlSeconds: 120,
    });
    expect(seen[1]?.body).toMatchObject({ approvalId: base.approvalId, resourceVersion: 3 });
  });

  test("a request whose arguments are withheld says why and cannot be approved", () => {
    const html = renderToStaticMarkup(
      <PendingInvocationList
        busyId={null}
        onDecide={noop}
        requests={[
          {
            id: "inv-2",
            serverId: SERVER.id,
            serverName: "Linear",
            toolId: TOOL.id,
            toolName: "create_issue",
            originKind: "pipeline",
            originCallId: "run-1:2",
            securityRevision: 2,
            approvedSchemaSha256: SHA,
            argsPreview: null,
            decision: "pending",
            executionState: "pending",
            expiresAt: "2026-12-01T05:10:00Z",
            createdAt: "2026-12-01T05:00:00Z",
          },
        ]}
      />,
    );
    expect(html).toContain("Arguments withheld");
    expect(html).not.toContain("No arguments supplied");
    expect(html.match(/<button[^>]*disabled/g)).toHaveLength(1);
  });

  test("pending durable invocation list renders server, tool, redacted args and decision buttons", () => {
    const html = renderToStaticMarkup(
      <PendingInvocationList
        busyId={null}
        onDecide={noop}
        requests={[
          {
            id: "inv-1",
            serverId: SERVER.id,
            serverName: "Linear",
            toolId: TOOL.id,
            toolName: "create_issue",
            originKind: "chat",
            originCallId: "call-1",
            securityRevision: 2,
            approvedSchemaSha256: SHA,
            argsPreview: { title: "Fix billing", token: "<redacted>" },
            decision: "pending",
            executionState: "pending",
            expiresAt: "2026-12-01T05:10:00Z",
            createdAt: "2026-12-01T05:00:00Z",
          },
        ]}
      />,
    );
    expect(html).toContain("Linear");
    expect(html).toContain("create_issue");
    expect(html).toContain("Approve");
    expect(html).toContain("Deny");
    expect(html).toContain("&lt;redacted&gt;");
  });

  test("approveToolRequest & denyToolRequest decide durable invocation when invocationId is set", async () => {
    const { api, seen } = mockApi(() => json({ id: "inv-1", decision: "approved" }));
    const req = {
      serverId: SERVER.id,
      serverName: "Linear",
      toolName: "create_issue",
      toolSchemaSha256: SHA,
      resourceVersion: 1,
      invocationId: "0193b5c2-0000-7000-8000-00000000d001",
      securityRevision: 4,
      args: { title: "Ship" },
    };
    await approveToolRequest(api, req);
    await denyToolRequest(api, req);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      [
        "POST",
        "/v1/mcp/requests/0193b5c2-0000-7000-8000-00000000d001/decision",
        { decision: "approved", expectedRevision: 4 },
      ],
      [
        "POST",
        "/v1/mcp/requests/0193b5c2-0000-7000-8000-00000000d001/decision",
        { decision: "denied", expectedRevision: 4 },
      ],
    ]);
  });

  test("server card highlights schema drift and offers Review drift action", () => {
    const drifted = {
      ...SERVER,
      canManageAccess: true,
      tools: [{ ...TOOL, observedSchemaSha256: "aaaaaaaaaaaaaaaa", catalogState: "drift" }],
    };
    const html = renderToStaticMarkup(
      <ServerCard
        server={drifted}
        busy={false}
        onAuth={noop}
        onShare={noop}
        onInspectTool={noop}
        onToggle={noop}
        onToggleTool={noop}
        onPolicy={noop}
        onDelete={noop}
      />,
    );
    expect(html).toContain("1 schema drift");
    expect(html).toContain("Review drift");
    expect(html).toContain("Sign in / Auth");
    expect(html).toContain("Share");
  });

  test("built-in catalog hides admin-disabled and already-connected apps and shows 1-click Connect", () => {
    const html = renderToStaticMarkup(
      <McpCatalogGrid
        connectingId={null}
        busy={false}
        onConnect={noop}
        items={[
          {
            id: "linear",
            name: "Linear",
            description: "Issues and cycles",
            endpointUrl: "https://mcp.linear.app/mcp",
            authMode: "oauth2",
            authHint: "OAuth",
            glyph: "auto",
            enabledByAdmin: true,
            connectionStatus: "not_connected",
            toolCount: 0,
          },
          {
            id: "github",
            name: "GitHub",
            description: "Repos and PRs",
            endpointUrl: "https://api.githubcopilot.com/mcp/",
            authMode: "oauth2",
            authHint: "OAuth",
            glyph: "workflow",
            enabledByAdmin: true,
            connectedServerId: "srv-gh",
            connectionStatus: "connected",
            toolCount: 12,
          },
          {
            id: "stripe",
            name: "Stripe",
            description: "Billing",
            endpointUrl: "https://mcp.stripe.com",
            authMode: "oauth2",
            authHint: "OAuth",
            glyph: "slides",
            enabledByAdmin: false,
            connectionStatus: "disabled",
            toolCount: 0,
          },
        ]}
      />,
    );
    expect(html).toContain("Linear");
    expect(html).toContain("Connect Linear");
    expect(html).not.toContain("GitHub");
    expect(html).not.toContain("Stripe");
  });
});

describe("pipelines", () => {
  const PIPE: PipelineDto = {
    id: "0193b5c2-0000-7000-8000-00000000e001",
    name: "Invoice triage",
    description: "",
    version: 1,
    createdAt: "2026-11-28T08:30:00.000Z",
    updatedAt: "2026-11-28T08:30:00.000Z",
    steps: [
      { index: 0, name: "Fetch", toolName: "echo", requiresApproval: false },
      { index: 1, name: "Post", toolName: "echo", requiresApproval: true },
    ],
  };

  test("builder caps at four steps and defaults tools to echo", () => {
    let draft = emptyPipelineDraft();
    for (let i = 0; i < 6; i++) draft = addStep(draft);
    expect(draft.steps).toHaveLength(MAX_STEPS);
    expect(pipelineSteps(draft)).toBeNull();
    draft = { ...draft, name: "Triage" };
    expect(pipelineSteps(draft)?.map((s) => [s.index, s.toolName])).toEqual([
      [0, "echo"],
      [1, "echo"],
      [2, "echo"],
      [3, "echo"],
    ]);
  });

  test("create, run with approvals, and delete", async () => {
    const run: PipelineRunDto = {
      id: "r1",
      pipelineId: PIPE.id,
      status: "succeeded",
      createdAt: PIPE.createdAt,
      updatedAt: PIPE.updatedAt,
      stepStates: [
        { index: 0, status: "succeeded" },
        { index: 1, status: "succeeded" },
      ],
    };
    const { api, seen } = mockApi((req) => {
      if (req.method === "DELETE") return new Response(null, { status: 204 });
      return req.path.endsWith("/run") ? json(run) : json(PIPE, 201);
    });
    const draft = {
      name: "Invoice triage",
      description: "",
      steps: [
        { name: "Fetch", toolName: "", requiresApproval: false },
        { name: "Post", toolName: "echo", requiresApproval: true },
      ],
    };
    expect(await savePipeline(api, [], draft)).toEqual([PIPE]);
    expect(await startRun(api, PIPE.id, [1])).toEqual(run);
    expect(await removePipeline(api, [PIPE], PIPE.id)).toEqual([]);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ["POST", "/v1/pipelines", { name: "Invoice triage", steps: PIPE.steps }],
      ["POST", `/v1/pipelines/${PIPE.id}/run`, { approvedStepIndices: [1] }],
      ["DELETE", `/v1/pipelines/${PIPE.id}`, null],
    ]);
  });

  test("a run shows persisted step statuses", () => {
    const run: PipelineRunDto = {
      id: "r1",
      pipelineId: PIPE.id,
      status: "awaiting_approval",
      createdAt: PIPE.createdAt,
      updatedAt: PIPE.updatedAt,
      stepStates: [
        { index: 0, status: "succeeded" },
        { index: 1, status: "awaiting_approval" },
      ],
    };
    const html = renderToStaticMarkup(
      <PipelineCard pipeline={PIPE} run={run} busy={false} onRun={noop} onDelete={noop} />,
    );
    expect(html).toContain("Run pipeline");
    expect(html).not.toContain("Run with approvals");
    expect(html).toContain('data-status="succeeded"');
    expect(html).toContain('data-status="awaiting_approval"');
    expect(html).toContain("Awaiting approval");
    const failed = renderToStaticMarkup(
      <PipelineCard
        pipeline={PIPE}
        run={{ ...run, status: "failed", stepStates: [{ index: 0, status: "failed" }] }}
        busy={false}
        onRun={noop}
        onDelete={noop}
      />,
    );
    expect(failed).toContain('data-status="failed"');
  });

  test("Wave 3: pinned MCP tool, KB scope, version publish, and approve & resume", async () => {
    const steps = pipelineSteps({
      name: "Triage",
      description: "Pin tools",
      steps: [
        {
          name: "Search",
          toolName: "kb_search",
          requiresApproval: false,
          kbIds: ["kb-1"],
        },
        {
          name: "Notify",
          toolName: "mcp:search_issues",
          requiresApproval: true,
          serverId: SERVER.id,
          toolId: TOOL.id,
          inputMapping: '{"q":"{{input}}"}',
        },
      ],
    });
    expect(steps).toEqual([
      { index: 0, name: "Search", toolName: "kb_search", requiresApproval: false, kbIds: ["kb-1"] },
      {
        index: 1,
        name: "Notify",
        toolName: "mcp:search_issues",
        requiresApproval: true,
        serverId: SERVER.id,
        toolId: TOOL.id,
        inputMapping: { q: "{{input}}" },
      },
    ]);
    expect(runTone("outcome_unknown")).toEqual({ label: "Outcome unknown", tone: "warning" });

    const { api, seen } = mockApi((req) => {
      if (req.method === "PATCH") return json({ ...PIPE, version: 2 });
      if (req.path.endsWith("/decision")) return json({ id: "inv-9", decision: "approved" });
      return json({
        id: "r2",
        pipelineId: PIPE.id,
        pipelineVersion: 2,
        status: "succeeded",
        createdAt: PIPE.createdAt,
        updatedAt: PIPE.updatedAt,
        stepStates: [
          { index: 0, status: "succeeded", attempt: 1 },
          { index: 1, status: "succeeded", attempt: 1 },
        ],
      });
    });
    const updated = await updatePipelineDef(api, [PIPE], PIPE.id, {
      name: "Invoice triage",
      description: "v2",
      steps: [{ name: "Fetch", toolName: "echo", requiresApproval: false }],
    });
    expect(updated?.[0]?.version).toBe(2);

    const pausedRun: PipelineRunDto = {
      id: "r2",
      pipelineId: PIPE.id,
      pipelineVersion: 2,
      status: "awaiting_approval",
      createdAt: PIPE.createdAt,
      updatedAt: PIPE.updatedAt,
      stepStates: [
        { index: 0, status: "succeeded", attempt: 1 },
        { index: 1, status: "awaiting_approval", invocationId: "inv-9", attempt: 1 },
      ],
    };
    const resumed = await approveAndResumePipelineRun(api, pausedRun);
    expect(resumed.status).toBe("succeeded");
    expect(seen.map((s) => [s.method, s.path])).toEqual([
      ["PATCH", `/v1/pipelines/${PIPE.id}`],
      ["POST", "/v1/mcp/requests/inv-9/decision"],
      ["POST", "/v1/pipeline-runs/r2/resume"],
    ]);

    const cardHtml = renderToStaticMarkup(
      <PipelineCard
        pipeline={PIPE}
        run={pausedRun}
        busy={false}
        onRun={noop}
        onResume={noop}
        onCancelRun={noop}
        onHistory={noop}
        onEdit={noop}
        onDelete={noop}
      />,
    );
    expect(cardHtml).toContain("Approve &amp; Resume");
    expect(cardHtml).toContain("Cancel run");
    expect(cardHtml).toContain("History");
    expect(cardHtml).toContain("Edit");
  });

  test("tabs are MCP Servers, Approvals, Pipelines with arrow-key wrap", () => {
    expect(TOOLS_TABS.map((t) => t.label)).toEqual(["MCP Servers", "Approvals", "Pipelines"]);
    expect(tabAfter("servers", "ArrowLeft")).toBe("pipelines");
    expect(tabAfter("pipelines", "ArrowRight")).toBe("servers");
    expect(tabAfter("approvals", "Enter")).toBeNull();
  });
});
