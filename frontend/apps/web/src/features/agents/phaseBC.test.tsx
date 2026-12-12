import { describe, expect, test } from "bun:test";
import {
  type AgentAnalyticsDto,
  type AgentDto,
  type AgentEvalsResponse,
  type McpApprovalRequest,
  type McpServerDto,
  type PipelineDto,
  decodeChatFrame,
} from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { ServerCard } from "../tools/McpServersPanel";
import { syncServer } from "../tools/tools";
import { ApprovalRequestCard } from "../workspace/ApprovalRequestCard";
import { applyToolEvent } from "../workspace/toolCalls";
import { AgentEditorView } from "./AgentEditorView";
import { AnalyticsPane } from "./AnalyticsPane";
import { EvalsPane } from "./EvalsPane";
import { PipelinePane } from "./PipelinePane";
import { PublishButton } from "./PublishControls";
import { draftFromAgent, draftToUpdate } from "./agentDraft";
import { configChanges, snapshotOf } from "./agentHistory";
import { draftOverride } from "./agentsApi";

const noop = () => undefined;
const noopAsync = async () => undefined;
const offline = apiWithFetch(async () => errorEnvelope(500, "x", "x"));
const AGENT_ID = "0193b5c2-0000-7000-8000-00000000b001";

function sampleAgent(over: Partial<AgentDto> = {}): AgentDto {
  return {
    id: AGENT_ID,
    name: "Ops Triage",
    description: "Escalates incidents with MCP + KB.",
    intendedPurpose: "Incident triage",
    modelId: "prime",
    systemPrompt: "Inspect tickets carefully.",
    openingQuestions: [],
    kbIds: ["kb-1"],
    toolIds: ["tool-1"],
    pipelineIds: ["pipe-1"],
    citeSources: true,
    onlyFromSources: false,
    riskTier: "medium",
    memoryEnabled: false,
    answerLength: "balanced",
    refusedTopics: "",
    status: "published",
    version: 2,
    publishedVersionId: "ver-2",
    draftRevision: 5,
    hasUnpublishedChanges: true,
    ownedByMe: true,
    createdAt: "2026-11-30T01:00:00.000Z",
    ...over,
  };
}

describe("Agents Phase B: MCP approval decoding, card & sync", () => {
  test("decodeChatFrame + applyToolEvent preserve approvalRequest payload", () => {
    const frame = {
      id: "run-1:3",
      event: "tool_result",
      data: JSON.stringify({
        kind: "tool_result",
        call_id: "call_1",
        name: "lookup_ticket",
        summary: "Approval required for lookup_ticket",
        ok: false,
        elapsed_ms: 9,
        approval_request: {
          serverId: "srv-1",
          serverName: "Support MCP",
          toolName: "lookup_ticket",
          toolSchemaSha256: "abc123",
          resourceVersion: 1,
          args: { ticket_id: "INC-42", env: "staging" },
        },
      }),
    };
    const event = decodeChatFrame(frame);
    expect(event?.type).toBe("tool_result");
    if (event?.type !== "tool_result") throw new Error("expected tool_result");
    expect(event.approvalRequest?.toolName).toBe("lookup_ticket");
    expect(event.approvalRequest?.args).toEqual({ ticket_id: "INC-42", env: "staging" });

    const trace = applyToolEvent([], event);
    expect(trace).toHaveLength(1);
    expect(trace[0]?.approvalRequest?.serverName).toBe("Support MCP");
  });

  test("ApprovalRequestCard renders tool name, exact JSON args, Approve & Run, and Deny", () => {
    const req: McpApprovalRequest = {
      serverId: "srv-1",
      serverName: "Support MCP",
      toolName: "lookup_ticket",
      toolSchemaSha256: "sha256hex",
      resourceVersion: 1,
      args: { ticket_id: "INC-42", env: "staging" },
    };
    const html = renderToStaticMarkup(<ApprovalRequestCard request={req} onApprove={noopAsync} />);
    expect(html).toContain("lookup_ticket");
    expect(html).toContain("Support MCP");
    expect(html).toContain("INC-42");
    expect(html).toContain("Approve &amp; Run");
    expect(html).toContain("Deny");
  });

  test("ServerCard shows Sync tools button and syncServer posts to /v1/mcp/servers/{id}/sync", async () => {
    const initial: McpServerDto = {
      id: "srv-1",
      name: "Linear MCP",
      endpointUrl: "https://mcp.example.com/mcp",
      credentialMode: "tenant_service",
      isEnabled: true,
      tools: [],
      createdAt: "2026-11-30T00:00:00.000Z",
    };
    const synced: McpServerDto = {
      ...initial,
      tools: [
        {
          id: "t-1",
          toolName: "search_issues",
          description: "Search tracker issues",
          schemaSha256: "deadbeef12345678",
          approvedSchemaSha256: "deadbeef12345678",
          observedSchemaSha256: "deadbeef12345678",
          catalogState: "active",
          lastSeenGeneration: 1,
          inputSchema: { type: "object", properties: {} },
          pinnedParams: {},
          isDelegatedEnabled: false,
          approvalPolicy: "ask",
        },
      ],
    };
    const html = renderToStaticMarkup(
      <ServerCard
        server={initial}
        busy={false}
        onSync={noop}
        onToggle={noop}
        onToggleTool={noop}
        onPolicy={noop}
        onDelete={noop}
      />,
    );
    expect(html).toContain("Sync tools");

    const { api, seen } = mockApi((req) => {
      if (req.method === "POST" && req.path === "/v1/mcp/servers/srv-1/sync") {
        return json(synced);
      }
      return errorEnvelope(404, "not_found", "unexpected");
    });
    const updated = await syncServer(api, [initial], "srv-1");
    expect(seen).toHaveLength(1);
    expect(updated[0]?.tools).toHaveLength(1);
    expect(updated[0]?.tools[0]?.toolName).toBe("search_issues");
  });
});

describe("Agents Phase C: Pipelines binding, Evals publish gate & Analytics", () => {
  test("draftToUpdate, draftOverride, and configChanges preserve & diff pipelineIds and skipEvalGate", () => {
    const a = sampleAgent({ pipelineIds: ["pipe-1"] });
    const d = draftFromAgent(a);
    expect(d.pipelineIds).toEqual(["pipe-1"]);

    const nextDraft = { ...d, pipelineIds: ["pipe-1", "pipe-2"] };
    const req = draftToUpdate(nextDraft, true, {
      expectedDraftRevision: 5,
      skipEvalGate: true,
    });
    expect(req.pipelineIds).toEqual(["pipe-1", "pipe-2"]);
    expect(req.skipEvalGate).toBe(true);

    const ov = draftOverride(nextDraft);
    expect(ov.pipelineIds).toEqual(["pipe-1", "pipe-2"]);

    const changes = configChanges(snapshotOf(d), snapshotOf(nextDraft));
    expect(
      changes.some(
        (c) => c.label === "Pipelines" && c.from === "1 pipeline" && c.to === "2 pipelines",
      ),
    ).toBe(true);
  });

  test("PipelinePane renders bind checkboxes when draft is provided", () => {
    const pipes: PipelineDto[] = [
      {
        id: "pipe-1",
        name: "Ops Triage",
        description: "Search KB then ping MCP",
        steps: [{ index: 0, name: "search", toolName: "kb_search", requiresApproval: false }],
        version: 1,
        createdAt: "2026-11-30T00:00:00.000Z",
        updatedAt: "2026-11-30T00:00:00.000Z",
      },
    ];
    const html = renderToStaticMarkup(
      <PipelinePane
        api={offline}
        draft={draftFromAgent(sampleAgent())}
        onChange={noop}
        initialPipelines={pipes}
      />,
    );
    expect(html).toContain('aria-label="Bind pipeline Ops Triage"');
    expect(html).toContain("checked");
  });

  test("EvalsPane & PublishButton surface Publish Gate status, results, and Admin override", () => {
    const evals: AgentEvalsResponse = {
      currentDraftRevision: 5,
      publishCheck: { satisfied: false, reason: "latest_failed" },
      activeRun: null,
      gateRequired: true,
      cases: [
        {
          id: "case-1",
          agentId: AGENT_ID,
          name: "Escalate P1",
          prompt: "Customer reports outage",
          expectedContains: ["Tier 2"],
          forbiddenContains: ["ignore"],
          expectedTools: ["lookup_ticket"],
          history: [],
          criteria: [],
          source: "manual",
          createdAt: "2026-11-30T01:00:00.000Z",
          updatedAt: "2026-11-30T01:00:00.000Z",
        },
      ],
      recentRuns: [
        {
          id: "run-1",
          agentId: AGENT_ID,
          draftRevision: 5,
          status: "failed",
          detailsHidden: false,
          passedCount: 0,
          totalCount: 1,
          trials: 1,
          completedTrials: 1,
          totalTrials: 1,
          durationMs: 420,
          createdAt: "2026-11-30T01:05:00.000Z",
          results: [
            {
              caseId: "case-1",
              name: "Escalate P1",
              result: "failed",
              passes: 0,
              failures: 1,
              errors: 0,
              flaky: false,
              trials: [
                {
                  status: "failed",
                  failureReasons: ['Expected tool not called: "lookup_ticket"'],
                  criteria: [],
                  toolsCalled: [],
                  toolStatuses: [],
                  replyPreview: "Checking status...",
                  elapsedMs: 420,
                },
              ],
            },
          ],
        },
      ],
    };

    const paneHtml = renderToStaticMarkup(
      <EvalsPane api={offline} agent={sampleAgent()} hasUnsaved={false} initialEvals={evals} />,
    );
    expect(paneHtml).toContain("Last run didn&#x27;t pass");
    expect(paneHtml).toContain("Escalate P1");
    expect(paneHtml).toContain("Expected tool not called");
    expect(paneHtml).toContain("Run tests");

    const popHtml = renderToStaticMarkup(
      <PublishButton
        nextVersion={3}
        publishing={false}
        disabled={false}
        evalGateBlocked
        canOverrideGate
        onOpenEvals={noop}
        onPublish={noop}
        initialOpen
      />,
    );
    expect(popHtml).toContain("Run and pass the saved tests");
    expect(popHtml).toContain("Open saved tests");
    expect(popHtml).toContain("Publish without passing the tests");
  });

  test("AnalyticsPane renders KPI cards, per-version table, per-tool table, and privacy note", () => {
    const analytics: AgentAnalyticsDto = {
      totalRuns: 42,
      failedRuns: 2,
      failureRate: 2 / 42,
      inputTokens: 12000,
      outputTokens: 4500,
      totalToolCalls: 19,
      failedToolCalls: 1,
      avgToolLatencyMs: 145,
      byVersion: [
        {
          agentVersionId: "ver-2",
          version: 2,
          runs: 42,
          failedRuns: 2,
          inputTokens: 12000,
          outputTokens: 4500,
          toolCalls: 19,
        },
      ],
      byTool: [
        {
          toolKind: "mcp",
          toolName: "lookup_ticket",
          nameHidden: false,
          calls: 12,
          failedCalls: 1,
          approvalRequests: 5,
          avgLatencyMs: 180,
        },
        {
          toolKind: "mcp",
          toolName: "",
          nameHidden: true,
          calls: 3,
          failedCalls: 0,
          approvalRequests: 0,
          avgLatencyMs: 90,
        },
      ],
    };

    const html = renderToStaticMarkup(
      <AnalyticsPane api={offline} agentId={AGENT_ID} initialAnalytics={analytics} />,
    );
    expect(html).toContain("Tools you can&#x27;t see");
    expect(html).toContain("16,500");
    expect(html).toContain("lookup_ticket");
    expect(html).toContain("180ms");
    expect(html).toContain("No chats are shown.");

    const editorHtml = renderToStaticMarkup(
      <AgentEditorView
        api={offline}
        agent={sampleAgent()}
        onBack={noop}
        onSaved={noop}
        onDelete={noopAsync}
        initialSection="feedback"
        initialSources={{ kbs: [], servers: [] }}
        initialAnalytics={analytics}
      />,
    );
    expect(editorHtml).toMatch(/<h2 tabindex="-1">Feedback<\/h2>/);
  });
});
