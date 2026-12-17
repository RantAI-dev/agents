import { describe, expect, test } from "bun:test";
import {
  type AgentDto,
  ApiRequestError,
  type ChatCitationDto,
  type ProjectDto,
} from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { ChatThreadView, promptBefore } from "./ChatThreadView";
import { Composer } from "./Composer";
import { ModePicker, filterProjects } from "./ComposerContext";
import { RecentRow, renamedTitle } from "./RecentRow";
import { UserMenu } from "./UserMenu";
import { type ChatThread, type ThreadMessage, emptyThread } from "./chatThread";
import { isSignedOut } from "./currentUser";
import {
  DEFAULT_CHAT_MODELS,
  DEFAULT_MODEL_ID,
  MODEL_OPTIONS,
  normalizeModelId,
  userFromMe,
  withDefaultModes,
} from "./data";

const MD = [
  "## Payment terms",
  "",
  "Standard is **30 days** [1]; government buyers may get 90 [2].",
  "",
  "| Buyer | Days |",
  "| --- | ---: |",
  "| Standard | 30 |",
  "",
  "```ts",
  "const days = 30;",
  "```",
].join("\n");

function cite(index: number): ChatCitationDto {
  return {
    index,
    docId: `0193b5c2-0000-7000-8000-00000000d00${index}`,
    kbId: "0193b5c2-0000-7000-8000-00000000a001",
    title: `Policy ${index}`,
    filename: `policy-${index}.pdf`,
    page: index,
    score: 0.5,
    snippet: `Passage ${index}.`,
  };
}

function thread(messages: ThreadMessage[], over: Partial<ChatThread> = {}): ChatThread {
  return { ...emptyThread(), messages, ...over };
}

const turn = (content: string, status: ThreadMessage["status"] = "done"): ThreadMessage[] => [
  { id: "u1", role: "user", content: "What are the terms?", status: "done" },
  { id: "a1", role: "assistant", content, status, citations: [cite(1), cite(2)] },
];

describe("markdown chat thread", () => {
  test("assistant turns render Markdown with citation pills inside it", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView thread={thread(turn(MD))} agentName="Contract reviewer" />,
    );
    expect(html).toMatch(/<h2>(<span>)+Payment terms(<\/span>)+<\/h2>/);
    expect(html).toMatch(/<strong>(<span>)+30 days(<\/span>)+<\/strong>/);
    expect(html).toContain("<table>");
    expect(html).toContain('data-lang="ts"');
    expect(html).toContain("Copy code");
    expect(html.match(/class="cite-pill"/g)).toHaveLength(2);
    expect(html).toContain("Answered by <b>Contract reviewer</b>");
    expect(html).toContain("rai-tile");
    // Markers inside code stay literal.
    expect(html).not.toContain("```");
  });

  test("user turns stay plain text, never Markdown", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView
        thread={thread([{ id: "u1", role: "user", content: "**not bold**", status: "done" }])}
      />,
    );
    expect(html).toContain("**not bold**");
    expect(html).not.toContain("<strong>");
  });

  test("finished answers get Copy, and Retry only on the latest when onRetry is given", () => {
    const two = [...turn("first"), ...turn("second").map((m) => ({ ...m, id: `${m.id}b` }))];
    const withRetry = renderToStaticMarkup(
      <ChatThreadView thread={thread(two)} onRetry={() => undefined} />,
    );
    expect(withRetry.match(/aria-label="Copy message"/g)).toHaveLength(2);
    expect(withRetry.match(/aria-label="Retry"/g)).toHaveLength(1);
    expect(withRetry).toContain("Answered by <b>Agents</b>");
    expect(withRetry).not.toContain("RantAI");

    const noRetry = renderToStaticMarkup(<ChatThreadView thread={thread(two)} />);
    expect(noRetry).not.toContain('aria-label="Retry"');
    expect(noRetry).toContain('aria-label="Copy message"');
  });

  test("a streaming answer has no footer actions yet", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView
        thread={thread(turn("Partial **answ", "streaming"), { streaming: true })}
        onRetry={() => undefined}
      />,
    );
    expect(html).toContain('aria-label="Agents is responding"');
    expect(html).not.toContain("Copy message");
    expect(html).not.toContain('aria-label="Retry"');
  });

  test("retry targets the nearest user prompt before the answer", () => {
    const msgs = [...turn("a"), { id: "u2", role: "user", content: "again", status: "done" }];
    expect(promptBefore(msgs as ThreadMessage[], 1)).toBe("What are the terms?");
    expect(promptBefore(msgs as ThreadMessage[], 0)).toBeNull();
  });

  test("the docked composer renders in the conversation pane", () => {
    const html = renderToStaticMarkup(
      <ChatThreadView thread={thread(turn("x"))} footer={<div id="docked" />} />,
    );
    expect(html).toMatch(/class="thread-split__main convo">.*<div id="docked"><\/div><\/div>/);
  });
});

describe("account profile", () => {
  const me = {
    displayName: "Ana Sari",
    email: "ana@acme.co",
    isAdmin: false,
    nickname: "",
    planTier: "pro",
    roleSlug: "member",
    tenantId: "t",
    tenantName: "Acme",
    userId: "u",
    workType: "",
    motion: { authoring: true, review: true, proposals: true, export: true },
  };

  test("maps /v1/me onto the sidebar account", () => {
    expect(userFromMe(me)).toEqual({
      name: "Ana Sari",
      email: "ana@acme.co",
      plan: "Pro",
      isAdmin: false,
      avatarUrl: null,
    });
    expect(userFromMe({ ...me, avatarUrl: "/v1/avatars/a1" }).avatarUrl).toBe("/v1/avatars/a1");
    expect(userFromMe({ ...me, displayName: " ", nickname: "" }).name).toBe("ana");
  });

  test("only a 401 counts as signed out", () => {
    const err = (status: number) => new ApiRequestError({ status, code: "unknown", message: "x" });
    expect(isSignedOut(err(401))).toBe(true);
    expect(isSignedOut(err(403))).toBe(false);
    expect(isSignedOut(err(0))).toBe(false);
    expect(isSignedOut(new Error("boom"))).toBe(false);
  });

  test("the account menu lists Settings, Usage, View all plans and Log out", () => {
    const html = renderToStaticMarkup(
      <UserMenu
        user={userFromMe(me)}
        collapsed={false}
        onOpenSettings={() => undefined}
        onSignOut={() => undefined}
        defaultOpen
      />,
    );
    expect(html).toContain("ana@acme.co");
    for (const label of ["Settings", "Usage", "View all plans", "Log out"]) {
      expect(html).toContain(`<span>${label}</span>`);
    }
    expect(html).not.toContain("Admin console");
  });
});

describe("recents rename and delete", () => {
  test("rows expose Rename and Delete only when handlers exist", () => {
    const chat = { id: "c1", title: "NDA summary" };
    const html = renderToStaticMarkup(
      <RecentRow chat={chat} active onRename={() => undefined} onDelete={() => undefined} />,
    );
    expect(html).toContain('aria-label="Rename NDA summary"');
    expect(html).toContain('aria-label="Delete NDA summary"');
    expect(html).toContain('aria-current="page"');
    expect(renderToStaticMarkup(<RecentRow chat={chat} active={false} />)).not.toContain("Rename");
  });

  test("a rename is trimmed and dropped when blank or unchanged", () => {
    expect(renamedTitle("  New title ", "Old")).toBe("New title");
    expect(renamedTitle("   ", "Old")).toBeNull();
    expect(renamedTitle("Old", "Old")).toBeNull();
    expect(renamedTitle("x".repeat(250), "Old")).toHaveLength(200);
  });
});

describe("home composer parity", () => {
  const project = (id: string, name: string) => ({ id, name }) as ProjectDto;

  test("greeting sits directly above the composer without suggestion chips, with the backdrop switch", () => {
    const html = renderToStaticMarkup(
      <Composer incognito={false} firstName="Ana" model="just-chat" onModelChange={() => 0} />,
    );
    const greeting = html.indexOf("home__greeting");
    const form = html.indexOf("<form");
    expect(greeting).toBeGreaterThan(-1);
    expect(form).toBeGreaterThan(greeting);
    expect(html).not.toContain('class="sugg"');
    expect(html).toContain('aria-label="Backdrop"');
    expect(html).toMatch(/checked="" value="dither"\/>Dither<\/label>/);
    expect(html).toMatch(/value="off"\/>Off<\/label>/);
  });

  test("mode pill uses the pixel tile, + opens the context menu, and no dead buttons remain", () => {
    const html = renderToStaticMarkup(
      <Composer
        incognito={false}
        firstName="Ana"
        model="knowledge-chat"
        onModelChange={() => 0}
        projects={[project("p1", "Q3 launch")]}
        selectedProjectId="p1"
        onSelectProject={() => 0}
      />,
    );
    expect(html).toContain("rai-tile rai-tile--sm rai-tile--agent");
    expect(html).toContain("Knowledge Chat");
    expect(html).toContain('aria-label="Add context"');
    expect(html).toContain('aria-haspopup="menu"');
    expect(html).not.toContain("Search the web");
    expect(html).toContain('class="ctx-project__in">in</span>');
    expect(html).toContain("Q3 launch");
  });

  test("project search filters by name, case-insensitively", () => {
    const list = [project("1", "Q3 launch"), project("2", "Thesis research")];
    expect(filterProjects(list, "THESIS").map((p) => p.id)).toEqual(["2"]);
    expect(filterProjects(list, " ")).toHaveLength(2);
  });

  test("chats and agents saved with the removed Auto option open on the default model", () => {
    expect(normalizeModelId("auto")).toBe(DEFAULT_MODEL_ID);
    expect(normalizeModelId("")).toBe(DEFAULT_MODEL_ID);
    expect(normalizeModelId(null)).toBe(DEFAULT_MODEL_ID);
    expect(normalizeModelId("prime")).toBe("prime");
  });

  test("Just Chat and Knowledge Chat lead default modes while ModelPicker lists pure LLM models", () => {
    expect(DEFAULT_CHAT_MODELS.map((o) => o.id)).toEqual(["just-chat", "knowledge-chat"]);
    expect(MODEL_OPTIONS.map((o) => o.id)).not.toContain("just-chat");
    expect(MODEL_OPTIONS.map((o) => o.id)).not.toContain("knowledge-chat");
    expect(MODEL_OPTIONS.map((o) => o.id)).not.toContain("auto");
    expect(MODEL_OPTIONS[0]?.id).toBe(DEFAULT_MODEL_ID);
    const custom = withDefaultModes([
      { id: "prime", label: "Prime", hint: "" },
      ...DEFAULT_CHAT_MODELS,
    ]);
    expect(custom.map((o) => o.id)).toEqual(["just-chat", "knowledge-chat", "prime"]);
  });

  test("docked composer locks mode/agent, hides project picker, and keeps LLM model switchable", () => {
    const html = renderToStaticMarkup(
      <Composer
        incognito={false}
        firstName="Ana"
        chatMode="knowledge-chat"
        model="prime"
        onModelChange={() => 0}
        docked
        projects={[project("p1", "Q3 launch")]}
        selectedProjectId="p1"
        onSelectProject={() => 0}
      />,
    );
    expect(html).toContain("ctx-locked");
    expect(html).toContain("Knowledge Chat");
    expect(html).not.toContain("No project");
    expect(html).not.toContain("Q3 launch");
    expect(html).not.toContain('aria-label="Select chat mode or agent"');
    expect(html).toContain('aria-label="Model: RantAI Prime"');
  });

  test("ModePicker renders real editable default agents without duplicating hardcoded modes", () => {
    const defaults: AgentDto[] = [
      {
        id: "def-jc",
        name: "My Everyday Chat",
        description: "Customized default assistant",
        intendedPurpose: "default:just-chat",
        riskTier: "low",
        systemPrompt: "",
        modelId: "auto",
        openingQuestions: [],
        citeSources: false,
        onlyFromSources: false,
        memoryEnabled: true,
        answerLength: "balanced",
        refusedTopics: "",
        status: "published",
        kbIds: [],
        toolIds: [],
        version: 2,
        createdAt: "2026-04-10T00:00:00Z",
      },
      {
        id: "def-kc",
        name: "Knowledge Chat",
        description: "Workspace KB grounding",
        intendedPurpose: "default:knowledge-chat",
        riskTier: "low",
        systemPrompt: "",
        modelId: "auto",
        openingQuestions: [],
        citeSources: true,
        onlyFromSources: false,
        memoryEnabled: true,
        answerLength: "balanced",
        refusedTopics: "",
        status: "published",
        kbIds: [],
        toolIds: [],
        version: 1,
        createdAt: "2026-04-10T00:00:00Z",
      },
    ];
    const html = renderToStaticMarkup(
      <ModePicker
        agents={defaults}
        selectedAgentId={null}
        chatMode="just-chat"
        open
        onOpenChange={() => 0}
        onPickMode={() => 0}
        onPickAgent={() => 0}
      />,
    );
    expect(html).toContain("My Everyday Chat");
    expect(html).toContain("Customized default assistant");
    expect(html.match(/Knowledge Chat/g)?.length).toBe(1);
    expect(html).not.toContain("General assistant without knowledge base grounding");
  });
});
