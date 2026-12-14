import { describe, expect, test } from "bun:test";
import type { AgentDto, KbDto, McpServerDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope, json, mockApi, sse } from "../../lib/testing";
import { AgentEditorView } from "./AgentEditorView";
import { AgentStart } from "./AgentStart";
import { AgentsList } from "./AgentsList";
import { ChangeList } from "./BuildPanel";
import { type AttachedServers, type EditorSection, newSentences, rowValue } from "./DraftPanel";
import { agentActions } from "./agentActions";
import {
  STARTER_TEMPLATES,
  draftFromAgent,
  draftFromTemplate,
  emptyDraft,
  insertVariable,
  isDirty,
  listSections,
  searchAgents,
} from "./agentDraft";
import {
  createAgentFromDraft,
  loadAgents,
  loadEditorSources,
  runTestTurn,
  saveAgentDraft,
} from "./agentsApi";
import { buildStep, diffDrafts, mergeDraft } from "./aiDraft";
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

  test("searches names and descriptions", () => {
    const all = [agent(), DRAFT];
    expect(searchAgents(all, " ").length).toBe(2);
    expect(searchAgents(all, "CLAUSES").map((a) => a.name)).toEqual(["Contract reviewer"]);
    expect(searchAgents(all, "nothing like it")).toEqual([]);
  });

  test("workspace defaults come first and never-published agents are apart", () => {
    const justChat = agent({ name: "Just Chat", intendedPurpose: "default:just-chat" });
    const { live, drafts } = listSections([agent(), DRAFT, justChat]);
    expect(live.map((a) => a.name)).toEqual(["Just Chat", "Contract reviewer"]);
    expect(drafts.map((a) => a.name)).toEqual(["Web designer"]);
  });

  test("a row offers chat only once published, and deleting is not one slip away", () => {
    const html = list([agent(), DRAFT]);
    expect(html).toContain("Flags unusual clauses.");
    expect(html.match(/>High risk</g)).toHaveLength(1);
    // A chat runs the published version, so the draft offers editing instead.
    expect(html.match(/>Chat</g)).toHaveLength(1);
    expect(html).toContain('aria-label="Continue editing Web designer"');
    expect(html).toMatch(/>Drafts<\/h2>.*Web designer/s);
    expect(html).not.toContain("Delete");
    expect(list([agent()])).not.toContain("Drafts");
  });

  test("a search without results can be undone", () => {
    const html = renderToStaticMarkup(
      <AgentsList
        agents={{ kind: "ready", data: [agent()] }}
        onRetry={noop}
        onCreate={noop}
        onChat={noop}
        onEdit={noop}
        initialQuery="zzz"
      />,
    );
    expect(html).toContain("No matching agents");
    expect(html).toContain("Show all agents");
  });

  test("loading, error and empty states", () => {
    const render = (agents: Parameters<typeof AgentsList>[0]["agents"]) =>
      renderToStaticMarkup(
        <AgentsList agents={agents} onRetry={noop} onCreate={noop} onChat={noop} onEdit={noop} />,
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

describe("a new agent", () => {
  test("starts as one question, with templates and plain instructions as other ways in", () => {
    const html = renderToStaticMarkup(
      <AgentStart
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        onBack={noop}
        onCreate={noopAsync}
      />,
    );
    expect(html).toContain("What should this agent do?");
    expect(html).toMatch(
      /aria-label="Create agent"[^>]*disabled=""|disabled=""[^>]*aria-label="Create agent"/,
    );
    expect(html).toMatch(/id="ag-start-templates" hidden=""/);
    for (const t of STARTER_TEMPLATES) expect(html).toContain(esc(t.label));
    expect(html).toContain("Write instructions");
  });

  test("is saved as a draft, never live", async () => {
    const [template] = STARTER_TEMPLATES;
    if (!template) throw new Error("no templates");
    const { api, seen } = mockApi((req) => json({ ...agent(), ...(req.body as object) }, 201));
    const created = await createAgentFromDraft(api, draftFromTemplate(template));
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual(["POST /v1/agents"]);
    expect(seen[0]?.body).toMatchObject({
      status: "draft",
      answerLength: template.draft.answerLength ?? "balanced",
    });
    expect(created.name).not.toBe("");
  });
});

describe("agent editor", () => {
  const editor = (section?: EditorSection) =>
    renderToStaticMarkup(
      <AgentEditorView
        api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
        agent={agent()}
        onBack={noop}
        onSaved={noop}
        onDelete={noopAsync}
        {...(section ? { initialSection: section } : {})}
        initialSources={{ kbs: [KB], servers: [SERVER] }}
      />,
    );

  test("shows the conversation beside the draft, with one row per setting", () => {
    const html = editor();
    const tabs = [...html.matchAll(/role="tab" id="ag-talk-(\w+)"/g)].map((m) => m[1]);
    expect(tabs).toEqual(["build", "test"]);
    expect(html).toContain("Live v3");
    expect(html).toContain("Live v3 is up to date.");
    expect(html).toContain("Publish v4");
    expect(html).toContain("Same as live");
    expect(html).toContain("Review contracts.");
    const rows = [
      ...html.matchAll(
        /<button type="button" data-opens="\w+"><span>([^<]+)<\/span><span class="ag-draft__value">([^<]*)/g,
      ),
    ];
    expect(rows.map((m) => [m[1], m[2]])).toEqual([
      ["Opening questions", "1"],
      ["Sources", "Clause library"],
      ["Tools and pipelines", "…"],
      ["Answer settings", "RantAI Prime, Balanced"],
      ["Auto routing", "Allowed"],
    ]);
  });

  test("a section takes the draft's place and leaves a way back", () => {
    const kb = editor("sources");
    expect(kb).toContain('aria-label="Back to the draft"');
    expect(kb).not.toContain('class="ag-draft"');
    expect(kb).toContain("Clause library");
    expect(kb).toMatch(/type="checkbox" checked=""/);
    expect(kb).toContain("Answer only from these sources");
    const tools = editor("tools");
    expect(tools).toContain('aria-label="Integrations"');
    expect(tools).not.toContain("search_tickets");
    expect(tools).toContain("Single tools (0 selected)");
    const answers = editor("answers");
    for (const label of ["Model", "Answer length", "Memory", "Refused topics", "Risk tier"])
      expect(answers).toContain(label);
    expect(editor("instructions")).toContain("{{user_name}}");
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
      { label: "Answer length", from: "Balanced", to: "Short" },
      { label: "Cite sources", from: "Off", to: "On" },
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
      cutOff: false,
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
      cutOff: false,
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

  test("a built-in agent shows its default instructions as a state, not as text", () => {
    const justChat = agent({
      id: "0193b5c2-0000-5000-8000-000000000001",
      name: "Just Chat",
      intendedPurpose: "default:just-chat",
      usesDefaultPrompt: true,
    });
    const render = (section?: EditorSection) =>
      renderToStaticMarkup(
        <AgentEditorView
          api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
          agent={justChat}
          onBack={noop}
          onSaved={noop}
          onDelete={noopAsync}
          {...(section ? { initialSection: section } : {})}
          initialSources={{ kbs: [KB], servers: [SERVER] }}
        />,
      );
    expect(render()).toContain("Uses RantAI&#x27;s default instructions.");
    expect(render()).not.toContain("Review contracts.");
    expect(render("basics")).not.toContain("Intended purpose");
    expect(editor("basics")).toContain("Intended purpose");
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

  test("a save that lands late keeps an undo made while it ran", () => {
    const before = draftFromAgent(agent());
    const sent = { ...before, answerLength: "short" as const };
    const undone = mergeDraft(sent, before, sent);
    const reply = draftFromAgent(agent({ answerLength: "short", name: "Trimmed" }));
    expect(mergeDraft(sent, reply, undone)).toEqual({ ...before, name: "Trimmed" });
  });

  test("a field the person settled first is not reported, and undo leaves it alone", () => {
    const asked = draftFromAgent(agent());
    const answer = { ...asked, answerLength: "short" as const, memoryEnabled: true };
    const now = { ...asked, answerLength: "thorough" as const };
    const step = buildStep(asked, answer, now);
    expect(step.changes).toEqual([{ label: "Memory", from: "Off", to: "On" }]);
    expect(step.partial).toBe(true);
    expect(buildStep(asked, answer, asked).partial).toBe(false);
    expect(mergeDraft(step.after, step.before, step.after)).toEqual(now);
    // The same choice by hand is the person's too.
    expect(buildStep(asked, answer, { ...now, answerLength: "short" }).changes).toHaveLength(1);
  });

  test("undo after a save still takes the change back, and only that change", () => {
    const before = draftFromAgent(agent());
    const after = { ...before, openingQuestions: ["New one"], answerLength: "short" as const };
    // A save replaces every list with an equal one, and the person has renamed the agent since.
    const now = { ...after, openingQuestions: ["New one"], name: "My reviewer" };
    expect(mergeDraft(after, before, now)).toEqual({ ...before, name: "My reviewer" });
  });
});

const editorOf = (a: AgentDto) =>
  renderToStaticMarkup(
    <AgentEditorView
      api={apiWithFetch(async () => errorEnvelope(500, "x", "x"))}
      agent={a}
      onBack={noop}
      onSaved={noop}
      onDelete={noopAsync}
      initialSources={{ kbs: [], servers: [] }}
    />,
  );

describe("around the draft", () => {
  test("only an agent people made can be deleted", () => {
    const labels = (builtIn: boolean) =>
      agentActions({ builtIn, deleting: false, onOpen: noop, onDelete: noop }).map((a) => a.label);
    expect(labels(false)).toContain("Delete agent");
    expect(labels(true)).toEqual(["Feedback", "Share", "History"]);
  });

  test("the tools row counts attached servers, also ones out of sight", () => {
    const value = (attached?: AttachedServers, toolIds: string[] = []) =>
      rowValue("tools", { ...emptyDraft(), toolIds }, { kbs: [], servers: [SERVER] }, attached);
    const notion = { id: "n-1", name: "Notion" };
    expect(value({ servers: [], hidden: 0 })).toBe("None");
    expect(value({ servers: [notion], hidden: 0 })).toBe("Notion");
    expect(value({ servers: [], hidden: 1 })).toBe("1 server");
    expect(value({ servers: [notion], hidden: 0 }, ["tool-1"])).toBe("2 servers");
    expect(value({ servers: [], hidden: 0 }, ["gone"])).toBe("1 tool");
    // Two servers may share a name, and one is never counted twice.
    expect(value({ servers: [notion, { ...notion, id: "n-2" }], hidden: 0 })).toBe("2 servers");
    expect(value({ servers: [{ id: SERVER.id, name: "Linear" }], hidden: 0 }, ["tool-1"])).toBe(
      "Linear",
    );
    // Not knowing is not "none".
    expect(value()).toBe("…");
    expect(value({ servers: [], hidden: 0, failed: true })).toBe("Didn't load");
  });

  test("saved tests stay reachable when their count did not load", () => {
    expect(editorOf(agent())).toMatch(/data-opens="tests"[^>]*>Saved tests</);
  });
});

describe("what a change says it did", () => {
  const base = draftFromAgent(agent());

  test("short values show both sides; long text only says it was rewritten", () => {
    const long = "Answer every question about leave in full sentences and name the policy used.";
    const changes = diffDrafts(
      { ...base, systemPrompt: `${long} Be warm.`, openingQuestions: [] },
      { ...base, systemPrompt: `${long} Be brief.`, modelId: "nano" },
    );
    expect(changes).toEqual([
      { label: "Model", from: "RantAI Prime", to: "RantAI Nano" },
      { label: "Instructions", from: "", to: "Rewritten" },
      { label: "Opening questions", from: "None", to: "1" },
    ]);
  });

  test("as many questions with other words are not shown as no change", () => {
    expect(diffDrafts(base, { ...base, openingQuestions: ["Another one"] })).toEqual([
      { label: "Opening questions", from: "", to: "Rewritten" },
    ]);
  });

  test("a first draft lists only new values", () => {
    const changes = [{ label: "Cite sources", from: "Off", to: "On" }];
    expect(renderToStaticMarkup(<ChangeList changes={changes} />)).toContain("<del>Off</del>");
    const first = renderToStaticMarkup(<ChangeList changes={changes} onlyNew />);
    expect(first).not.toContain("<del>");
    expect(first).toContain("<ins>On</ins>");
  });

  test("only sentences the saved draft lacks are marked", () => {
    const marks = newSentences(
      "Review contracts. Cite v1.2 clauses. Be brief.",
      "Review contracts. Be brief.",
    );
    expect(marks.map((s) => s.text).join("")).toBe(
      "Review contracts. Cite v1.2 clauses. Be brief.",
    );
    expect(
      marks
        .filter((s) => s.isNew)
        .map((s) => s.text)
        .join(""),
    ).toBe("Cite v1.2 clauses. ");
  });
});
