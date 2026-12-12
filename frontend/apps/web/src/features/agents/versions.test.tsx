import { describe, expect, test } from "bun:test";
import type { AgentDto, AgentVersionDto, ChatCitationDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope, json, mockApi } from "../../lib/testing";
import { AgentEditorView } from "./AgentEditorView";
import { HistoryPane } from "./HistoryPane";
import { PublishButton } from "./PublishControls";
import { TestMessage, TestPanel, testHistory, testTarget } from "./TestPanel";
import { draftFromAgent, publishState } from "./agentDraft";
import {
  configChanges,
  lineDiff,
  promptDiff,
  snapshotOf,
  versionMeta,
  wordDiff,
} from "./agentHistory";
import { isDraftConflict, loadVersions, rollbackToVersion, saveAgentDraft } from "./agentsApi";

const noop = () => undefined;
const noopAsync = async () => undefined;
const offline = apiWithFetch(async () => errorEnvelope(500, "x", "x"));
const AGENT_ID = "0193b5c2-0000-7000-8000-00000000a001";

function agent(over: Partial<AgentDto> = {}): AgentDto {
  return {
    id: AGENT_ID,
    name: "Contract reviewer",
    description: "Flags unusual clauses.",
    intendedPurpose: "Legal",
    modelId: "prime",
    systemPrompt: "Review contracts.\nQuote the clause.",
    openingQuestions: ["Review this NDA", "  "],
    kbIds: ["kb-1"],
    toolIds: [],
    citeSources: true,
    onlyFromSources: false,
    riskTier: "low",
    memoryEnabled: false,
    answerLength: "balanced",
    refusedTopics: "",
    status: "published",
    version: 3,
    publishedVersionId: "ver-3",
    draftRevision: 7,
    hasUnpublishedChanges: false,
    createdAt: "2026-11-28T08:00:00.000Z",
    ...over,
  };
}

function version(n: number, over: Partial<AgentVersionDto> = {}): AgentVersionDto {
  const a = agent();
  return {
    id: `ver-${n}`,
    agentId: AGENT_ID,
    version: n,
    publishedBy: "user-1",
    publishedByName: "Ayu Lestari",
    changeSummary: `Change ${n}`,
    name: a.name,
    description: a.description,
    systemPrompt: a.systemPrompt,
    modelId: a.modelId,
    openingQuestions: a.openingQuestions,
    citeSources: a.citeSources,
    onlyFromSources: a.onlyFromSources,
    memoryEnabled: a.memoryEnabled,
    answerLength: a.answerLength,
    refusedTopics: a.refusedTopics,
    kbIds: a.kbIds,
    toolIds: a.toolIds,
    isLive: false,
    createdAt: `2026-11-2${n}T09:30:00.000Z`,
    ...over,
  };
}

const V1 = version(1, {
  systemPrompt: "Review contracts.\nBe thorough.",
  answerLength: "thorough",
  kbIds: [],
  changeSummary: "First release",
});
const V2 = version(2);
const V3 = version(3, { isLive: true });

const history = (over: Partial<Parameters<typeof HistoryPane>[0]> = {}) =>
  renderToStaticMarkup(
    <HistoryPane
      api={offline}
      agent={agent()}
      draft={draftFromAgent(agent())}
      hasUnsaved={false}
      onRolledBack={noop}
      onConflict={noop}
      initialVersions={[V1, V3, V2]}
      {...over}
    />,
  );

describe("version history", () => {
  test("lists versions newest first with a Live badge and rollback only on older ones", () => {
    const html = history();
    const order = [...html.matchAll(/class="ag-hist__v">v(\d)</g)].map((m) => m[1]);
    expect(order).toEqual(["3", "2", "1"]);
    expect(html.match(/>Live</g)).toHaveLength(1);
    expect(html).toContain("First release");
    expect(html).toContain("Ayu Lestari");
    expect(html).toContain("Rollback to v2");
    expect(html).toContain("Rollback to v1");
    expect(html).not.toContain("Rollback to v3");
    expect(versionMeta(snapshotOf(V1))).toEqual(["prime", "0 KBs", "0 tools", "thorough"]);
  });

  test("the inspector diffs an old version's prompt and settings against live", () => {
    const html = history({ initialOpen: "ver-1" });
    expect(html).toContain("− Live v3");
    expect(html).toContain("+ v1");
    expect(html).toContain("Answer length");
    expect(html).toContain("is-change");
    expect(html).toContain("<del>Quote the clause.</del>");
    expect(html).toContain("<ins>Be thorough.</ins>");
    expect(wordDiff("Cite sources.", "Cite sources. Be brief.")).toEqual([
      { kind: "same", text: "Cite sources." },
      { kind: "add", text: " Be brief." },
    ]);
    expect(configChanges(snapshotOf(V3), snapshotOf(V1))).toEqual([
      { label: "Answer length", from: "balanced", to: "thorough" },
      { label: "Knowledge", from: "1 KB", to: "0 KBs" },
    ]);
  });

  test("the live version compares against the current draft", () => {
    const draft = { ...draftFromAgent(agent()), systemPrompt: "Review contracts." };
    const html = history({ initialOpen: "ver-3", draft, hasUnsaved: true });
    expect(html).toContain("Current draft (unsaved)");
    expect(html).toContain("− Draft");
    expect(html).toMatch(/is-add[^>]*>.*Quote the clause\./);
    expect(history({ initialOpen: "ver-2" })).toContain("Same settings as Live v3");
  });

  test("line diff keeps shared lines and marks the rest", () => {
    expect(lineDiff("a\nb\nc", "a\nx\nc")).toEqual([
      { kind: "same", text: "a" },
      { kind: "del", text: "b" },
      { kind: "add", text: "x" },
      { kind: "same", text: "c" },
    ]);
    expect(lineDiff("same", "same")).toEqual([{ kind: "same", text: "same" }]);
  });

  test("an edited line diffs word by word, keeping whitespace", () => {
    const words = wordDiff("Be warm and brief.", "Be warm, brief and exact.");
    expect(
      words
        .filter((w) => w.kind !== "del")
        .map((w) => w.text)
        .join(""),
    ).toBe("Be warm, brief and exact.");
    expect(
      words
        .filter((w) => w.kind !== "add")
        .map((w) => w.text)
        .join(""),
    ).toBe("Be warm and brief.");
    expect(promptDiff("intro\nBe brief.", "intro\nBe very brief.\nCite.")).toEqual([
      { kind: "same", text: "intro" },
      {
        kind: "change",
        text: "Be very brief.",
        words: [
          { kind: "same", text: "Be" },
          { kind: "add", text: " very" },
          { kind: "same", text: " brief." },
        ],
      },
      { kind: "add", text: "Cite." },
    ]);
  });

  test("loads versions and rolls back through the versions routes", async () => {
    const rolled = agent({ version: 4, publishedVersionId: "ver-4" });
    const { api, seen } = mockApi((req) =>
      req.method === "GET"
        ? json({ data: [V1, V3, V2], publishedVersionId: "ver-3" })
        : json(rolled),
    );
    expect((await loadVersions(api, AGENT_ID)).map((v) => v.version)).toEqual([3, 2, 1]);
    expect(await rollbackToVersion(api, AGENT_ID, "ver-1", 7)).toEqual(rolled);
    expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
      `GET /v1/agents/${AGENT_ID}/versions`,
      `POST /v1/agents/${AGENT_ID}/versions/ver-1/rollback`,
    ]);
    expect(seen[1]?.body).toEqual({ expectedDraftRevision: 7 });
  });

  test("the editor's History renders the timeline", () => {
    const html = renderToStaticMarkup(
      <AgentEditorView
        api={offline}
        agent={agent()}
        onBack={noop}
        onSaved={noop}
        onDelete={noopAsync}
        initialSection="history"
        initialSources={{ kbs: [], servers: [] }}
        initialVersions={[V3, V2]}
      />,
    );
    expect(html).toContain('aria-label="Published versions"');
    expect(html).toContain("Rollback to v2");
  });
});

describe("draft and publish state", () => {
  test("Live vN, whether edits await publishing, or Not live for a never-published agent", () => {
    expect(publishState(agent(), false)).toEqual({
      kind: "published",
      version: 3,
      pendingEdits: false,
    });
    expect(publishState(agent({ hasUnpublishedChanges: true }), false)).toMatchObject({
      pendingEdits: true,
    });
    expect(publishState(agent(), true)).toMatchObject({ pendingEdits: true });
    expect(publishState(agent({ status: "draft", publishedVersionId: null }), true)).toEqual({
      kind: "draft",
    });
    const render = (a: AgentDto) =>
      renderToStaticMarkup(
        <AgentEditorView
          api={offline}
          agent={a}
          onBack={noop}
          onSaved={noop}
          onDelete={noopAsync}
          initialSources={{ kbs: [], servers: [] }}
        />,
      );
    const pending = render(agent({ hasUnpublishedChanges: true }));
    expect(pending).toContain("Live v3 stays as it is until you publish.");
    expect(pending).toContain("Unpublished changes");
    const draft = render(agent({ status: "draft", publishedVersionId: null, version: 1 }));
    expect(draft).toContain(">Not live<");
    expect(draft).not.toContain("Live v");
    expect(draft).toContain(">Publish<");
  });

  test("Publish is disabled when nothing differs from the live version", () => {
    const button = (a: AgentDto) =>
      renderToStaticMarkup(
        <AgentEditorView
          api={offline}
          agent={a}
          onBack={noop}
          onSaved={noop}
          onDelete={noopAsync}
          initialSources={{ kbs: [], servers: [] }}
        />,
      ).match(/<button[^>]*aria-haspopup="dialog"[^>]*>/)?.[0];
    expect(button(agent())).toContain("disabled");
    expect(button(agent({ hasUnpublishedChanges: true }))).not.toContain("disabled");
  });

  test("the publish popover asks for an optional note", () => {
    const html = renderToStaticMarkup(
      <PublishButton
        nextVersion={4}
        publishing={false}
        disabled={false}
        onPublish={noop}
        initialOpen
      />,
    );
    expect(html).toContain("What changed? (optional)");
    expect(html.match(/Publish v4/g)?.length).toBeGreaterThanOrEqual(2);
  });

  test("saves carry the draft revision and the publish note", async () => {
    const { api, seen } = mockApi((req) => json({ ...agent(), ...(req.body as object) }));
    const draft = draftFromAgent(agent());
    await saveAgentDraft(api, AGENT_ID, draft, false, { expectedDraftRevision: 7 });
    await saveAgentDraft(api, AGENT_ID, draft, true, {
      expectedDraftRevision: 8,
      changeSummary: "  Shorter answers ",
    });
    expect(seen[0]?.body).toMatchObject({ expectedDraftRevision: 7, publish: false });
    expect(seen[0]?.body).not.toHaveProperty("changeSummary");
    expect(seen[1]?.body).toMatchObject({
      expectedDraftRevision: 8,
      publish: true,
      changeSummary: "Shorter answers",
    });
  });

  test("a 409 is a draft conflict; the banner offers Reload", async () => {
    const { api } = mockApi(() => errorEnvelope(409, "conflict", "stale"));
    const err = await saveAgentDraft(api, AGENT_ID, draftFromAgent(agent()), false, {
      expectedDraftRevision: 6,
    }).catch((e: unknown) => e);
    expect(isDraftConflict(err)).toBe(true);
    expect(isDraftConflict(new Error("boom"))).toBe(false);
    const html = renderToStaticMarkup(
      <AgentEditorView
        api={offline}
        agent={agent()}
        onBack={noop}
        onSaved={noop}
        onDelete={noopAsync}
        initialSources={{ kbs: [], servers: [] }}
        initialConflict
      />,
    );
    expect(html).toContain("Someone else saved a newer draft.");
    expect(html).toContain(">Reload<");
  });
});

const CITES: ChatCitationDto[] = [
  {
    index: 1,
    docId: "doc-1",
    kbId: "kb-1",
    title: "NDA playbook",
    filename: "nda.pdf",
    snippet: "Mutual NDAs last two years.",
    page: 4,
    score: 0.9,
  },
];

describe("test sandbox", () => {
  const panel = (over: Partial<Parameters<typeof TestPanel>[0]> = {}) =>
    renderToStaticMarkup(
      <TestPanel
        api={offline}
        agent={agent()}
        draft={draftFromAgent(agent())}
        hasUnsaved={false}
        {...over}
      />,
    );

  test("names what it tests and offers the opening questions as starters", () => {
    const clean = panel();
    expect(clean).toContain("Testing live v3");
    expect(clean).toContain('aria-label="Opening questions"');
    expect(clean.match(/class="ag-test__starter"/g)).toHaveLength(1);
    expect(clean).toContain("Review this NDA");
    expect(clean).not.toContain("Save draft to test");
    const edited = panel({ hasUnsaved: true });
    expect(edited).toContain("Testing the draft");
    expect(edited).toContain("ag-test__dot is-edited");
    expect(testTarget(agent({ hasUnpublishedChanges: true }), false)).toEqual({
      label: "Testing the draft",
      edited: true,
    });
  });

  test("replies render citations; an empty pending reply shows Thinking", () => {
    const cited = renderToStaticMarkup(
      <TestMessage entry={{ id: 1, role: "agent", text: "Two years [1].", citations: CITES }} />,
    );
    expect(cited).toContain("cite-pill");
    expect(cited).toContain('aria-label="Sources"');
    expect(cited).toContain("NDA playbook");
    const thinking = renderToStaticMarkup(
      <TestMessage entry={{ id: 1, role: "agent", text: "", pending: true }} />,
    );
    expect(thinking).toContain("Thinking…");
  });

  test("history replays only exchanges that got a reply", () => {
    expect(
      testHistory([
        { id: 0, role: "user", text: "hi" },
        { id: 1, role: "agent", text: "hello" },
        { id: 2, role: "user", text: "and?" },
        { id: 3, role: "agent", text: "Couldn't reach the agent.", failed: true },
        { id: 4, role: "user", text: "now" },
        { id: 5, role: "agent", text: "half", pending: true },
        { id: 6, role: "user", text: "whose?" },
        { id: 7, role: "agent", text: "kept", retracted: { reasonCode: "pii_output" } },
      ]),
    ).toEqual([
      { role: "user", content: "hi" },
      { role: "assistant", content: "hello" },
    ]);
  });
});
