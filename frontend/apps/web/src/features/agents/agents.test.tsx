import { describe, expect, test } from "bun:test";
import type { AgentDto, KbDto, McpServerDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope, json, mockApi, sse } from "../../lib/testing";
import { AgentEditorView } from "./AgentEditorView";
import { capabilities } from "./AgentPreviewCard";
import { AgentsList } from "./AgentsList";
import { CreateAgentView } from "./CreateAgentView";
import type { EditorTab } from "./EditorPanes";
import {
  BUILDER_STEPS,
  STARTER_TEMPLATES,
  agentMeta,
  applyBuilderAnswer,
  draftFromAgent,
  draftFromTemplate,
  emptyDraft,
  filterAgents,
  insertVariable,
  isDirty,
} from "./agentDraft";
import {
  createAgentFromDraft,
  loadAgents,
  loadEditorSources,
  runTestTurn,
  saveAgentDraft,
} from "./agentsApi";
import { mergeDraft } from "./aiDraft";
import { applyBuildRequest } from "./buildRequest";

const noop = () => undefined;
const noopAsync = async () => undefined;
const esc = (s: string) => s.replaceAll("&", "&amp;");

function agent(over: Partial<AgentDto> = {}): AgentDto {
  return {
    id: "0193b5c2-0000-7000-8000-00000000a001",
    name: "Contract reviewer",
    description: "Flags unusual clauses.",
    intendedPurpose: "Legal",
    modelId: "prime",
    systemPrompt: "Review contracts.",
    openingQuestions: ["Review this NDA"],
    kbIds: ["kb-1"],
    toolIds: [],
    citeSources: true,
    onlyFromSources: false,
    riskTier: "low",
    memoryEnabled: false,
    answerLength: "balanced",
    refusedTopics: "",
    status: "published",
    publishedVersionId: "0193b5c2-0000-7000-8000-00000000b001",
    version: 3,
    createdAt: "2026-11-28T08:00:00.000Z",
    ...over,
  };
}

const DRAFT = agent({
  id: "0193b5c2-0000-7000-8000-00000000a002",
  name: "Web designer",
  description: "Turns briefs into landing pages.",
  status: "draft",
  publishedVersionId: null,
  riskTier: "high",
  kbIds: [],
  toolIds: ["t1", "t2"],
  version: 1,
});

const KB: KbDto = {
  id: "kb-1",
  name: "Clause library",
  description: "",
  documentCount: 38,
  externalKbId: "x",
  createdAt: "2026-11-01T00:00:00.000Z",
};
const SERVER: McpServerDto = {
  id: "srv-1",
  name: "Linear",
  endpointUrl: "https://mcp.example/linear",
  credentialMode: "shared",
  isEnabled: true,
  createdAt: "2026-11-01T00:00:00.000Z",
  tools: [
    {
      id: "tool-1",
      toolName: "search_tickets",
      description: "Search tickets",
      approvalPolicy: "ask",
      isDelegatedEnabled: true,
      pinnedParams: null,
      schemaSha256: "ab",
      approvedSchemaSha256: "ab",
      observedSchemaSha256: "ab",
      catalogState: "active",
      lastSeenGeneration: 1,
    },
  ],
};

function list(agents: AgentDto[]) {
  return renderToStaticMarkup(
    <AgentsList
      agents={{ kind: "ready", data: agents }}
      onRetry={noop}
      onCreate={noop}
      onChat={noop}
      onEdit={noop}
      onDelete={noopAsync}
    />,
  );
}

describe("agents list", () => {
  test("loads every page of GET /v1/agents", async () => {
    const { api, seen } = mockApi((req) =>
      req.path === "/v1/agents"
        ? json({ data: [agent()], nextCursor: DRAFT.id })
        : json({ data: [DRAFT], nextCursor: null }),
    );
    const agents = await loadAgents(api);
    expect(agents.map((a) => a.name)).toEqual(["Contract reviewer", "Web designer"]);
    expect(seen.map((r) => r.path)).toEqual(["/v1/agents", `/v1/agents?cursor=${DRAFT.id}`]);
  });

  test("filters by status and search text", () => {
    const all = [agent(), DRAFT];
    expect(filterAgents(all, "all", "").length).toBe(2);
    expect(filterAgents(all, "published", "").map((a) => a.name)).toEqual(["Contract reviewer"]);
    expect(filterAgents(all, "drafts", "").map((a) => a.name)).toEqual(["Web designer"]);
    expect(filterAgents(all, "all", "CLAUSES").map((a) => a.name)).toEqual(["Contract reviewer"]);
    expect(filterAgents(all, "drafts", "clauses")).toEqual([]);
  });

  test("cards show quiet metadata and a pill only for drafts or high risk", () => {
    expect(agentMeta(agent())).toEqual(["prime", "v3", "1 KB", "0 tools"]);
    const html = list([agent(), DRAFT]);
    expect(html).toContain("Contract reviewer");
    expect(html).toContain("prime");
    expect(html).toContain("2 tools");
    expect(html.match(/rai-badge--warning/g)).toHaveLength(1);
    expect(html.match(/rai-badge--danger/g)).toHaveLength(1);
    expect(html).not.toContain("rai-badge--success");
    // A chat runs the published version, so the draft offers editing instead.
    expect(html.match(/>Chat</g)).toHaveLength(1);
    expect(html.match(/>Continue editing</g)).toHaveLength(1);
    expect(html.match(/>Edit</g)).toHaveLength(1);
    expect(html).toContain('aria-label="Delete Web designer"');
    for (const t of STARTER_TEMPLATES) expect(html).toContain(esc(t.label));
  });

  test("initial filter narrows the rendered grid", () => {
    const html = renderToStaticMarkup(
      <AgentsList
        agents={{ kind: "ready", data: [agent(), DRAFT] }}
        onRetry={noop}
        onCreate={noop}
        onChat={noop}
        onEdit={noop}
        onDelete={noopAsync}
        initialFilter="drafts"
      />,
    );
    expect(html).toContain("Web designer");
    expect(html).not.toContain("Contract reviewer");
  });

  test("loading, error and empty states", () => {
    const render = (agents: Parameters<typeof AgentsList>[0]["agents"]) =>
      renderToStaticMarkup(
        <AgentsList
          agents={agents}
          onRetry={noop}
          onCreate={noop}
          onChat={noop}
          onEdit={noop}
          onDelete={noopAsync}
        />,
      );
    expect(render({ kind: "loading" })).toContain('aria-busy="true"');
    const failed = render({ kind: "error", reason: "offline", message: "x" });
    expect(failed).toContain("Agents didn&#x27;t load");
    expect(failed).toContain("Try again");
    expect(render({ kind: "ready", data: [] })).toContain("No agents yet");
  });

  test("delete calls DELETE /v1/agents/{id}", async () => {
    const { api, seen } = mockApi(() => new Response(null, { status: 204 }));
    await api.deleteAgent(DRAFT.id);
    expect(seen).toHaveLength(1);
    expect(seen[0]?.method).toBe("DELETE");
    expect(seen[0]?.path).toBe(`/v1/agents/${DRAFT.id}`);
  });
});

describe("create agent (chat-first)", () => {
  test("one-tap answers fill the draft, and only Create agent persists it", async () => {
    let draft = emptyDraft();
    draft = applyBuilderAnswer(draft, "purpose", "Customer support");
    draft = applyBuilderAnswer(draft, "length", "Short");
    draft = applyBuilderAnswer(draft, "sources", "Only from sources");
    expect(draft.name).toBe("Support assistant");
    expect(draft.answerLength).toBe("short");
    expect(draft.onlyFromSources).toBe(true);

    const { api, seen } = mockApi((req) => json({ ...agent(), ...(req.body as object) }, 201));
    expect(seen).toHaveLength(0);
    const created = await createAgentFromDraft(api, draft);
    expect(seen).toHaveLength(1);
    expect(seen[0]?.method).toBe("POST");
    expect(seen[0]?.path).toBe("/v1/agents");
    expect(seen[0]?.body).toMatchObject({
      name: "Support assistant",
      intendedPurpose: "Customer support",
      answerLength: "short",
      citeSources: true,
      onlyFromSources: true,
      status: "draft",
    });
    expect(created.name).toBe("Support assistant");
  });

  test("freeform purpose becomes the draft's name and instructions", () => {
    const d = applyBuilderAnswer(emptyDraft(), "purpose", "Plan team offsites");
    expect(d.name).toBe("Plan team offsites");
    expect(d.systemPrompt).toContain("Plan team offsites");
  });

  test("renders the builder chips and a live preview of a template", () => {
    const template = STARTER_TEMPLATES[1] ?? null;
    const html = renderToStaticMarkup(
      <CreateAgentView
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        initialDraft={draftFromTemplate(template)}
        onBack={noop}
        onCreate={noopAsync}
      />,
    );
    for (const chip of BUILDER_STEPS[0]?.chips ?? []) expect(html).toContain(esc(chip));
    expect(html).toContain("Policy &amp; Contract Q&amp;A");
    expect(html).toContain('aria-label="Agent preview"');
    expect(html).toContain("Only from sources");
    expect(html).toContain("Medium risk");
    expect(html).toContain("What does our leave policy say?");
    expect(html).toContain("Step 1 of 3");
    expect(html).toContain(">Build with AI<");
    expect(html).toContain(">Configure manually<");
    expect(html).toMatch(/checked="" value="ai"/);
    expect(html).toContain(">Save draft<");
    expect(html).toContain(">Publish agent<");
    expect(html).toContain("rai-tile--agent");
    expect(html).not.toContain('aria-label="Agent details"');
  });

  test("manual mode is a full form with themed menus and no native select", () => {
    const html = renderToStaticMarkup(
      <CreateAgentView
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        initialDraft={draftFromTemplate(STARTER_TEMPLATES[0] ?? null)}
        onBack={noop}
        onCreate={noopAsync}
        initialManual
      />,
    );
    expect(html).toMatch(/checked="" value="manual"/);
    expect(html).toContain('aria-label="Agent details"');
    expect(html).not.toContain('aria-label="Builder conversation"');
    expect(html).toContain('aria-label="Answer length"');
    expect(html).toContain('aria-label="Model"');
    expect(html).not.toContain("<select");
    for (const v of ["{{user_name}}", "{{today}}", "{{project}}"]) expect(html).toContain(v);
    expect(html).toContain('aria-label="New opening question"');
    expect(html).toContain('aria-expanded="false"');
    expect(html).toContain("Advanced settings");
    expect(html).toContain('aria-label="Agent preview"');
    expect(html).toContain("Triage this ticket");
  });

  test("preview badges follow the draft and leave quiet defaults out", () => {
    const base = emptyDraft();
    expect(capabilities(base, "Auto").map((c) => c.label)).toEqual(["Auto", "Balanced answers"]);
    const loud = { ...base, citeSources: true, memoryEnabled: true, riskTier: "high" as const };
    expect(capabilities(loud, "RantAI Prime")).toEqual([
      { label: "RantAI Prime", tone: "accent" },
      { label: "Balanced answers", tone: "neutral" },
      { label: "Cites sources", tone: "neutral" },
      { label: "Memory on", tone: "neutral" },
      { label: "High risk", tone: "danger" },
    ]);
    const only = capabilities({ ...loud, onlyFromSources: true }, "x").map((c) => c.label);
    expect(only).toContain("Only from sources");
    expect(only).not.toContain("Cites sources");

    const attached = capabilities(
      { ...base, kbIds: ["kb-1"], toolIds: ["t-1", "t-2"] },
      "Auto",
    ).map((c) => c.label);
    expect(attached).toContain("1 KB");
    expect(attached).toContain("2 tools");
  });

  test("manual mode allows attaching knowledge bases and MCP tools during creation", () => {
    const draft = { ...emptyDraft(), kbIds: [KB.id], toolIds: ["tool-1"] };
    const html = renderToStaticMarkup(
      <CreateAgentView
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        initialDraft={draft}
        onBack={noop}
        onCreate={noopAsync}
        initialManual
        initialSources={{ kbs: [KB], servers: [SERVER] }}
      />,
    );
    expect(html).toContain("Knowledge bases");
    expect(html).toContain("Clause library");
    expect(html).toContain("1 of 1 selected");
    expect(html).not.toContain("search_tickets");
    expect(html).toContain("1 attached");
    expect(html).toContain(">1 KB<");
    expect(html).toContain(">1 tool<");
  });
});

describe("agent editor", () => {
  const editor = (tab: EditorTab) =>
    renderToStaticMarkup(
      <AgentEditorView
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        agent={agent()}
        onBack={noop}
        onSaved={noop}
        onDelete={noopAsync}
        initialTab={tab}
        initialSources={{ kbs: [KB], servers: [SERVER] }}
      />,
    );

  test("has the nine tabs, live version, status and publish label", () => {
    const html = editor("general");
    const tabs = [...html.matchAll(/role="tab" id="ag-tab-(\w+)"/g)].map((m) => m[1]);
    expect(tabs).toEqual([
      "general",
      "knowledge",
      "tools",
      "pipeline",
      "evals",
      "analytics",
      "access",
      "history",
      "advanced",
    ]);
    expect(html).toContain("rai-tile");
    expect(html).toContain("Published · v3");
    expect(html).toContain("Publish v4");
    expect(html).toContain("Save draft");
    expect(html).toContain("{{user_name}}");
    expect(html).not.toContain("Unpublished edits");
  });

  test("knowledge and tools tabs bind live KBs and MCP tools", () => {
    const kb = editor("knowledge");
    expect(kb).toContain("Clause library");
    expect(kb).toMatch(/type="checkbox" checked=""/);
    expect(kb).toContain("Answer only from these sources");
    const tools = editor("tools");
    expect(tools).toContain('aria-label="Integrations"');
    expect(tools).not.toContain("search_tickets");
    expect(tools).toContain("Direct tool bindings (0 selected)");
    expect(editor("access")).toContain("Delete agent");
    expect(editor("advanced")).toContain("Refused topics");
  });

  test("loads KBs and MCP servers, tolerating one failing list", async () => {
    const { api } = mockApi((req) =>
      req.path.startsWith("/v1/kb")
        ? json({ data: [KB], nextCursor: null })
        : errorEnvelope(503, "unavailable", "down"),
    );
    const sources = await loadEditorSources(api);
    expect(sources.kbs.map((k) => k.name)).toEqual(["Clause library"]);
    expect(sources.servers).toEqual([]);
  });

  test("Publish sends status published with publish: true; Save draft does not", async () => {
    const { api, seen } = mockApi((req) =>
      json({ ...agent(), version: 4, ...(req.body as object) }),
    );
    const edited = { ...draftFromAgent(agent()), name: "Contract checker", toolIds: ["tool-1"] };
    expect(isDirty(edited, agent())).toBe(true);
    await saveAgentDraft(api, agent().id, edited, true);
    await saveAgentDraft(api, agent().id, edited, false);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      `PATCH /v1/agents/${agent().id}`,
      `PATCH /v1/agents/${agent().id}`,
    ]);
    expect(seen[0]?.body).toMatchObject({
      name: "Contract checker",
      toolIds: ["tool-1"],
      status: "published",
      publish: true,
    });
    // A draft save leaves status alone so the server keeps the live version published.
    expect(seen[1]?.body).toMatchObject({ publish: false });
    expect(seen[1]?.body).not.toHaveProperty("status");
  });

  test("Build panel turns a plain request into field edits and a diff", () => {
    const base = { ...draftFromAgent(agent()), citeSources: false };
    const { draft, changes } = applyBuildRequest(base, "make answers short and cite sources");
    expect(draft.answerLength).toBe("short");
    expect(draft.citeSources).toBe(true);
    expect(changes).toEqual([
      { label: "Answer length", from: "balanced", to: "short" },
      { label: "Cite sources", from: "off", to: "on" },
    ]);
    const refined = applyBuildRequest(base, "always greet the user by name");
    expect(refined.draft.systemPrompt).toBe("Review contracts.\nAlways greet the user by name.");
    expect(refined.changes[0]?.label).toBe("Instructions");
    expect(applyBuildRequest(base, "rename it to Clause bot").draft.name).toBe("Clause bot");
    expect(applyBuildRequest(base, "high risk").draft.riskTier).toBe("high");
  });

  test("variable chips append to the instructions", () => {
    expect(insertVariable("", "{{today}}")).toBe("{{today}}");
    expect(insertVariable("Hi", "{{user_name}}")).toBe("Hi {{user_name}}");
  });

  test("Test streams the live draft to /v1/agents/{id}/test, keeping the first token", async () => {
    const { api, seen } = mockApi(() =>
      sse([
        'event: start\ndata: {"kind":"run_started"}\n\n',
        'event: delta\ndata: {"kind":"message_delta","text":"Hi "}\n\n',
        'event: delta\ndata: {"kind":"message_delta","text":"there"}\n\n',
        'event: done\ndata: {"kind":"run_completed"}\n\n',
      ]),
    );
    const unsaved = { ...draftFromAgent(agent()), systemPrompt: "Be terse." };
    const partials: string[] = [];
    const result = await runTestTurn(api, agent().id, unsaved, "hello", [], (u) =>
      partials.push(u.reply),
    );
    expect(result).toEqual({
      reply: "Hi there",
      citations: [],
      toolCalls: [],
      retracted: null,
      failed: false,
      reason: null,
    });
    expect(partials).toEqual(["Hi ", "Hi there"]);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      `POST /v1/agents/${agent().id}/test`,
    ]);
    expect(seen[0]?.body).toMatchObject({
      content: "hello",
      history: [],
      draftOverride: { systemPrompt: "Be terse.", kbIds: ["kb-1"], citeSources: true },
    });
  });

  test("Test drops a withdrawn answer and everything sent with it", async () => {
    const { api } = mockApi(() =>
      sse([
        'event: tool_call\ndata: {"call_id":"c1","name":"kb_search"}\n\n',
        'event: delta\ndata: {"text":"NIK 3171011708450001"}\n\n',
        'event: retract\ndata: {"reason_code":"pii_output","slot":1}\n\n',
        'event: retract\ndata: {"reason_code":"pii_output","slot":0}\n\n',
        'event: delta\ndata: {"text":"late"}\n\n',
        "event: done\ndata: {}\n\n",
      ]),
    );
    const live: string[] = [];
    const result = await runTestTurn(api, agent().id, draftFromAgent(agent()), "who?", [], (u) =>
      live.push(u.reply),
    );
    expect(live).toEqual(["", "NIK 3171011708450001", ""]);
    expect(result).toEqual({
      reply: "",
      citations: [],
      toolCalls: [],
      retracted: { reasonCode: "pii_output" },
      failed: false,
      reason: null,
    });
  });

  test("Test masks the part of an answer the server redacts", async () => {
    const { api } = mockApi(() =>
      sse([
        'event: delta\ndata: {"text":"Call 0812 now"}\n\n',
        'event: redact\ndata: {"start":5,"end":9,"label":"PHONE","slot":0}\n\n',
        "event: done\ndata: {}\n\n",
      ]),
    );
    const result = await runTestTurn(
      api,
      agent().id,
      draftFromAgent(agent()),
      "who?",
      [],
      () => undefined,
    );
    expect(result.reply).toBe("Call [PHONE] now");
    expect(result.retracted).toBeNull();
  });

  test("Test tracks tool steps from tool_call/tool_result and settles any left running", async () => {
    const { api } = mockApi(() =>
      sse([
        'event: tool_call\ndata: {"call_id":"c1","name":"kb_search"}\n\n',
        'event: tool_result\ndata: {"call_id":"c1","name":"kb_search","summary":"3 hits","ok":true,"elapsed_ms":120}\n\n',
        'event: tool_call\ndata: {"call_id":"c2","name":"kb_read"}\n\n',
        'event: delta\ndata: {"text":"Net 30."}\n\n',
        "event: done\ndata: {}\n\n",
      ]),
    );
    const live: string[] = [];
    const result = await runTestTurn(api, agent().id, draftFromAgent(agent()), "terms?", [], (u) =>
      live.push(u.toolCalls.map((c) => `${c.name}:${c.status}`).join(",")),
    );
    expect(live).toEqual([
      "kb_search:running",
      "kb_search:ok",
      "kb_search:ok,kb_read:running",
      "kb_search:ok,kb_read:running",
    ]);
    expect(result.toolCalls).toEqual([
      { callId: "c1", name: "kb_search", status: "ok", summary: "3 hits", elapsedMs: 120 },
      { callId: "c2", name: "kb_read", status: "stopped" },
    ]);
  });

  test("built-in default agents show Default badge, remain editable, and hide Delete controls", () => {
    const justChat = agent({
      id: "0193b5c2-0000-5000-8000-000000000001",
      name: "Just Chat",
      intendedPurpose: "default:just-chat",
    });
    const knowledgeChat = agent({
      id: "0193b5c2-0000-5000-8000-000000000002",
      name: "Knowledge Chat",
      intendedPurpose: "default:knowledge-chat",
    });
    const custom = agent({ id: "0193b5c2-0000-7000-8000-000000000003", name: "Custom Helper" });
    const listHtml = renderToStaticMarkup(
      <AgentsList
        agents={{ kind: "ready", data: [justChat, knowledgeChat, custom] }}
        onRetry={noop}
        onCreate={noop}
        onChat={noop}
        onEdit={noop}
        onDelete={noopAsync}
      />,
    );
    expect(listHtml).toContain("Just Chat");
    expect(listHtml).toContain("Knowledge Chat");
    expect(listHtml).toContain(">Default<");
    expect(listHtml).not.toContain('aria-label="Delete Just Chat"');
    expect(listHtml).not.toContain('aria-label="Delete Knowledge Chat"');
    expect(listHtml).toContain('aria-label="Delete Custom Helper"');

    const generalHtml = renderToStaticMarkup(
      <AgentEditorView
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        agent={justChat}
        onBack={noop}
        onSaved={noop}
        onDelete={noopAsync}
        initialTab="general"
        initialSources={{ kbs: [KB], servers: [SERVER] }}
      />,
    );
    expect(generalHtml).toContain(">Default<");
    expect(generalHtml).not.toContain("Intended purpose");

    const accessHtml = renderToStaticMarkup(
      <AgentEditorView
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        agent={knowledgeChat}
        onBack={noop}
        onSaved={noop}
        onDelete={noopAsync}
        initialTab="access"
        initialSources={{ kbs: [KB], servers: [SERVER] }}
      />,
    );
    expect(accessHtml).toContain("Workspace default");
    expect(accessHtml).not.toContain("Delete agent");
  });
});

describe("a drafting answer that arrives late", () => {
  test("changes what it was asked to, and keeps what the person edited meanwhile", () => {
    const asked = draftFromAgent(agent());
    const answer = { ...asked, systemPrompt: "From the model", answerLength: "short" as const };
    const now = { ...asked, systemPrompt: "Typed by hand", name: "My reviewer" };
    expect(mergeDraft(asked, answer, now)).toEqual({
      ...asked,
      name: "My reviewer",
      systemPrompt: "Typed by hand",
      answerLength: "short",
    });
  });
});
