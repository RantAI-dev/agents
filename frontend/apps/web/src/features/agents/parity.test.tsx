import { describe, expect, test } from "bun:test";
import type { AgentDto, McpServerDto, PipelineDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { errorEnvelope, json, mockApi, sse } from "../../lib/testing";
import { AccessPane } from "./AccessPane";
import { ToolsPane } from "./EditorPanes";
import { PipelinePane } from "./PipelinePane";
import { ToolPicker, pickableTools } from "./ToolPicker";
import { draftFromAgent, emptyDraft, setIds, withoutServerTools } from "./agentDraft";
import {
  createAgentFromDraft,
  grantAccess,
  loadAccess,
  revokeAccess,
  runTestTurn,
} from "./agentsApi";
import { agentGlyph, draftWithAi, toDraftPayload } from "./aiDraft";

const AGENT_ID = "0193b5c2-0000-7000-8000-00000000a001";
const TENANT = "0193b5c2-0000-7000-8000-0000000000t1";
const USER = "0193b5c2-0000-7000-8000-0000000000u1";

const AGENT: AgentDto = {
  id: AGENT_ID,
  name: "Contract reviewer",
  description: "Flags unusual clauses.",
  intendedPurpose: "Legal",
  modelId: "prime",
  systemPrompt: "Review contracts.",
  openingQuestions: [],
  kbIds: [],
  toolIds: [],
  citeSources: false,
  onlyFromSources: false,
  riskTier: "low",
  memoryEnabled: false,
  answerLength: "balanced",
  refusedTopics: "",
  status: "draft",
  version: 1,
  createdAt: "2026-11-28T08:00:00.000Z",
};

describe("AI builder", () => {
  test("posts the prompt and current draft to /v1/agents/draft and diffs the reply", async () => {
    const base = draftFromAgent(AGENT);
    const { api, seen } = mockApi(() =>
      json({
        draft: { ...toDraftPayload(base), answerLength: "short", citeSources: true },
        summary: "Shorter answers, with sources.",
        usedLlm: true,
      }),
    );
    const out = await draftWithAi(api, base, "make it brief and cite");
    expect(seen[0]?.method).toBe("POST");
    expect(seen[0]?.path).toBe("/v1/agents/draft");
    expect(seen[0]?.body).toEqual({
      prompt: "make it brief and cite",
      currentDraft: toDraftPayload(base),
    });
    expect(out.source).toBe("ai");
    expect(out.summary).toBe("Shorter answers, with sources.");
    expect(out.draft.answerLength).toBe("short");
    expect(out.draft.riskTier).toBe("low");
    expect(out.changes.map((c) => c.label)).toEqual(["Answer length", "Cite sources"]);
  });

  test("falls back to the local rules when the endpoint is unreachable", async () => {
    const { api } = mockApi(() => errorEnvelope(503, "unavailable", "down"));
    const out = await draftWithAi(api, draftFromAgent(AGENT), "make answers short");
    expect(out.source).toBe("offline");
    expect(out.draft.answerLength).toBe("short");
    expect(out.changes).toEqual([{ label: "Answer length", from: "balanced", to: "short" }]);
  });

  test("Publish agent creates it published; Save draft creates a draft", async () => {
    const { api, seen } = mockApi((req) => json({ ...AGENT, ...(req.body as object) }, 201));
    await createAgentFromDraft(api, emptyDraft(), true);
    await createAgentFromDraft(api, emptyDraft());
    expect(seen[0]?.body).toMatchObject({ status: "published" });
    expect(seen[1]?.body).toMatchObject({ status: "draft" });
  });

  test("glyphs follow the agent's words", () => {
    expect(agentGlyph({ name: "Policy Q&A", description: "" })).toBe("shield");
    expect(agentGlyph({ name: "Web designer", description: "" })).toBe("browser");
    expect(agentGlyph({ name: "Helper", description: "" })).toBe("mascot");
  });
});

describe("test chat", () => {
  test("turns replay earlier history and never create a chat", async () => {
    const { api, seen } = mockApi(() =>
      sse([
        'event: delta\ndata: {"kind":"message_delta","text":"ok"}\n\n',
        'event: done\ndata: {"kind":"run_completed"}\n\n',
      ]),
    );
    const draft = draftFromAgent(AGENT);
    const first = await runTestTurn(api, AGENT_ID, draft, "hi", [], () => undefined);
    const history = [
      { role: "user", content: "hi" },
      { role: "assistant", content: first.reply },
    ];
    await runTestTurn(api, AGENT_ID, draft, "again", history, () => undefined);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      `POST /v1/agents/${AGENT_ID}/test`,
      `POST /v1/agents/${AGENT_ID}/test`,
    ]);
    expect(seen[1]?.body).toMatchObject({ content: "again", history });
  });

  test("a failed run reports the server's reason", async () => {
    const { api } = mockApi(() =>
      sse(['event: failed\ndata: {"kind":"run_failed","reason":"model unavailable"}\n\n']),
    );
    const r = await runTestTurn(api, AGENT_ID, draftFromAgent(AGENT), "hi", [], () => undefined);
    expect(r).toMatchObject({ failed: true, reason: "model unavailable" });
  });
});

describe("access grants", () => {
  const GRANT = { principalKind: "user", principalId: USER, accessLevel: "edit", label: "Ana" };

  test("loads grants, the tenant and the admin directory", async () => {
    const { api } = mockApi((req) => {
      if (req.path.endsWith("/grants")) return json({ data: [GRANT] });
      if (req.path === "/v1/me") return json({ tenantId: TENANT });
      if (req.path === "/v1/admin/users")
        return json({ data: [{ userId: USER, displayName: "Ana", email: "a@x" }] });
      return errorEnvelope(403, "forbidden", "no");
    });
    const access = await loadAccess(api, AGENT_ID);
    expect(access.grants).toEqual([GRANT]);
    expect(access.tenantId).toBe(TENANT);
    expect(access.principals).toEqual([{ kind: "user", id: USER, label: "Ana" }]);
  });

  test("upsert POSTs the grant and replaces the earlier row; revoke DELETEs by principal", async () => {
    const { api, seen } = mockApi((req) =>
      req.method === "POST"
        ? json({ ...(req.body as object), label: "Ana" })
        : new Response(null, { status: 204 }),
    );
    const upgraded = await grantAccess(api, AGENT_ID, [GRANT], {
      principalKind: "user",
      principalId: USER,
      accessLevel: "admin",
    });
    expect(seen[0]?.path).toBe(`/v1/agents/${AGENT_ID}/grants`);
    expect(seen[0]?.body).toEqual({
      principalKind: "user",
      principalId: USER,
      accessLevel: "admin",
    });
    expect(upgraded).toHaveLength(1);
    expect(upgraded[0]?.accessLevel).toBe("admin");
    const left = await revokeAccess(api, AGENT_ID, upgraded, USER);
    expect(seen[1]?.method).toBe("DELETE");
    expect(seen[1]?.path).toBe(`/v1/agents/${AGENT_ID}/grants/${USER}`);
    expect(left).toEqual([]);
  });

  test("the pane shows shared people and the workspace toggle on", () => {
    const html = renderToStaticMarkup(
      <AccessPane
        api={mockApi(() => json({})).api}
        agentId={AGENT_ID}
        draft={draftFromAgent(AGENT)}
        onChange={() => undefined}
        onDelete={() => undefined}
        deleting={false}
        initialAccess={{
          grants: [
            GRANT,
            { principalKind: "tenant", principalId: TENANT, accessLevel: "view", label: "Acme" },
          ],
          tenantId: TENANT,
          principals: [],
        }}
      />,
    );
    expect(html).toContain("Everyone in workspace");
    expect(html).toMatch(/role="switch" aria-checked="true"/);
    expect(html).toContain("Ana");
    expect(html).toContain('aria-label="Remove Ana"');
    expect(html).toContain('aria-label="User ID"');
    expect(html).not.toContain(">Acme<");
  });
});

describe("tools and pipeline tabs", () => {
  const SERVER: McpServerDto = {
    id: "srv-1",
    name: "Linear",
    endpointUrl: "https://mcp.example/linear",
    credentialMode: "personal",
    isEnabled: true,
    createdAt: "2026-11-01T00:00:00.000Z",
    tools: [
      {
        id: "t1",
        toolName: "search",
        description: "",
        approvalPolicy: "automatic",
        isDelegatedEnabled: false,
        pinnedParams: null,
        schemaSha256: "a",
        approvedSchemaSha256: "a",
        observedSchemaSha256: "a",
        catalogState: "active",
        lastSeenGeneration: 1,
      },
      {
        id: "t2",
        toolName: "post",
        description: "",
        approvalPolicy: "disabled",
        isDelegatedEnabled: false,
        pinnedParams: null,
        schemaSha256: "b",
        approvedSchemaSha256: "b",
        observedSchemaSha256: "b",
        catalogState: "active",
        lastSeenGeneration: 1,
      },
    ],
  };
  const PIPE: PipelineDto = {
    id: "0193b5c2-0000-7000-8000-00000000e001",
    name: "Invoice triage",
    description: "",
    version: 1,
    createdAt: "2026-11-28T08:30:00.000Z",
    updatedAt: "2026-11-28T08:30:00.000Z",
    steps: [{ index: 0, name: "Fetch", toolName: "echo", requiresApproval: true }],
  };

  const picker = (toolIds: string[], open: string[] = [], server = SERVER) =>
    renderToStaticMarkup(
      <ToolPicker
        servers={[server]}
        toolIds={toolIds}
        onChange={() => undefined}
        defaultOpenIds={open}
      />,
    );

  test("an integration lists its tools only after it is opened", () => {
    const closed = renderToStaticMarkup(
      <ToolsPane draft={emptyDraft()} onChange={() => undefined} servers={[SERVER]} />,
    );
    expect(closed).toContain("Linear");
    expect(closed).toContain("2 tools");
    expect(closed).not.toContain(">search<");
    expect(picker(["t1"])).toContain("1 of 2 selected");
    const open = picker([], ["srv-1"]);
    expect(open).toContain(">search<");
    expect(open).toContain('aria-label="Select all Linear tools"');
  });

  test("select all covers one integration and keeps the rest", () => {
    expect(setIds(["other", "t1"], ["t1", "t2"], true)).toEqual(["other", "t1", "t2"]);
    expect(setIds(["other", "t1", "t2"], ["t1", "t2"], false)).toEqual(["other"]);
  });

  test("a removed tool shows only while it is picked", () => {
    const tools = SERVER.tools.map((t) => (t.id === "t2" ? { ...t, catalogState: "removed" } : t));
    const server = { ...SERVER, tools };
    expect(pickableTools(server, []).map((t) => t.id)).toEqual(["t1"]);
    expect(pickableTools(server, ["t2"]).map((t) => t.id)).toEqual(["t1", "t2"]);
    expect(picker(["t2"], ["srv-1"], server)).toContain(">Removed<");
  });

  test("each tool shows its approval policy", () => {
    const html = picker([], ["srv-1"]);
    expect(html).toContain('data-policy="automatic"');
    expect(html).toContain(">Automatic<");
    expect(html).toContain(">Disabled<");
  });

  test("the pipeline tab lists workspace pipelines with a Run button", () => {
    const html = renderToStaticMarkup(
      <PipelinePane api={mockApi(() => json({})).api} initialPipelines={[PIPE]} />,
    );
    expect(html).toContain("Invoice triage");
    expect(html).toContain("1 step · 1 need approval");
    expect(html).toContain('aria-label="Run Invoice triage"');
  });
});

test("attaching or detaching a server takes only its own tools off the draft", () => {
  const server = { tools: [{ id: "t1" }, { id: "t2" }] } as Parameters<
    typeof withoutServerTools
  >[1];
  expect(withoutServerTools(["t1", "other", "t2"], server)).toEqual(["other"]);
});
