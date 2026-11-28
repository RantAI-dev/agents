import { describe, expect, test } from "bun:test";
import type { AgentDto, ChatCitationDto, PrismDto, ProjectDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { json, mockApi } from "../../lib/testing";
import { searchPassages } from "../knowledge/knowledge";
import { KnowledgeHits, ResultGroups, SearchView } from "./SearchView";
import { filterAll, groupResults, scoreMatch, shouldSearchKb } from "./search";

const PROJECT = {
  id: "p1",
  name: "Q3 launch",
  description: "Vendor contracts for the launch",
  instructions: "",
  createdAt: "2026-11-28T08:30:00.000Z",
  updatedAt: "2026-11-28T08:30:00.000Z",
} satisfies ProjectDto;

const AGENT = {
  id: "a1",
  name: "Contract reviewer",
  description: "Reviews vendor payment terms",
} as AgentDto;

const PRISM = {
  id: "pr1",
  title: "Q3 pricing page",
  kind: "page",
  latestVersion: 2,
  createdAt: "2026-11-28T08:30:00.000Z",
} satisfies PrismDto;

const RECENTS = [
  { id: "c1", title: "Payment terms in vendor draft" },
  { id: "c2", title: "Board review deck outline" },
];

const SOURCES = { recents: RECENTS, projects: [PROJECT], agents: [AGENT], prisms: [PRISM] };
const noop = () => undefined;

describe("unified filter", () => {
  test("matches across chats, agents, projects and prisms; every word must match", () => {
    const vendor = filterAll("vendor", SOURCES);
    expect(vendor.map((r) => `${r.kind}:${r.id}`).sort()).toEqual([
      "agent:a1",
      "chat:c1",
      "project:p1",
    ]);
    expect(filterAll("q3", SOURCES).map((r) => r.id)).toEqual(["p1", "pr1"]);
    expect(filterAll("board deck", SOURCES).map((r) => r.id)).toEqual(["c2"]);
    expect(filterAll("board vendor", SOURCES)).toEqual([]);
    expect(filterAll("   ", SOURCES)).toEqual([]);
  });

  test("title prefix outranks substring outranks description; case and accents ignored", () => {
    expect(scoreMatch("pay", "Payment")).toBe(0);
    expect(scoreMatch("ment", "Payment")).toBe(1);
    expect(scoreMatch("terms", "Reviewer", "payment terms")).toBe(3);
    expect(scoreMatch("cafe", "Café notes")).toBe(0);
  });

  test("groups render in a fixed order with counts", () => {
    const results = filterAll("vendor", SOURCES);
    expect(groupResults(results).map((g) => g.label)).toEqual(["Chats", "Agents", "Projects"]);
    const html = renderToStaticMarkup(<ResultGroups results={results} onOpen={noop} />);
    expect(html.indexOf("Chats")).toBeLessThan(html.indexOf("Agents"));
    expect(html).toContain("Payment terms in vendor draft");
    expect(html).toContain("Contract reviewer");
    expect(html).toContain("Q3 launch");
  });

  test("the view filters instantly from its starting query", () => {
    const { api } = mockApi(() => json({ data: [] }));
    const html = renderToStaticMarkup(
      <SearchView
        api={api}
        recents={RECENTS}
        projects={[PROJECT]}
        onOpenChat={noop}
        onNavigate={noop}
        defaultQuery="board"
      />,
    );
    expect(html).toContain('type="search"');
    expect(html).toContain("Board review deck outline");
    expect(html).not.toContain("Payment terms in vendor draft");
  });
});

describe("live knowledge search", () => {
  const HIT: ChatCitationDto = {
    index: 1,
    docId: "d1",
    kbId: "k1",
    title: "Finance policy 2025",
    filename: "finance.md",
    page: 11,
    score: 0.81,
    snippet: "Terms up to 90 days are for government buyers only.",
  };

  test("searches all knowledge bases (no kbIds) and only for meaningful queries", async () => {
    const { api, seen } = mockApi(() => json({ hits: [HIT] }));
    expect(shouldSearchKb("90")).toBe(false);
    expect(shouldSearchKb("90 days")).toBe(true);
    expect(await searchPassages(api, "90 days")).toEqual([HIT]);
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ["POST", "/v1/kb/search", { query: "90 days" }],
    ]);
  });

  test("renders passages with page, score and quote", () => {
    const html = renderToStaticMarkup(
      <KnowledgeHits state={{ kind: "done", hits: [HIT] }} onOpen={noop} />,
    );
    expect(html).toContain('aria-label="Knowledge"');
    expect(html).toContain("Finance policy 2025");
    expect(html).toContain("p.11");
    expect(html).toContain("0.81");
    expect(html).toContain("government buyers only");
    expect(renderToStaticMarkup(<KnowledgeHits state={{ kind: "idle" }} onOpen={noop} />)).toBe("");
    expect(
      renderToStaticMarkup(<KnowledgeHits state={{ kind: "searching" }} onOpen={noop} />),
    ).toContain("Searching knowledge");
  });
});
