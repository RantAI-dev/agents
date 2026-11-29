import { describe, expect, test } from "bun:test";
import type { AgentDto, PrismDto, ProjectDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentsList } from "../features/agents/AgentsList";
import { NewAgentModal } from "../features/agents/NewAgentModal";
import { emptyDraft } from "../features/agents/agentDraft";
import { PrismsGallery } from "../features/prisms/PrismsGallery";
import { McpServersPanel } from "../features/tools/McpServersPanel";
import { PipelinesPanel } from "../features/tools/PipelinesPanel";
import { ToolsView } from "../features/tools/ToolsView";
import { ProjectsView } from "../features/workspace/ProjectsView";
import { apiWithFetch } from "../lib/api";
import { OwnershipTabs, filterByOwnership } from "./OwnershipTabs";

const noop = () => undefined;
const noopAsync = async () => undefined;
const dummyApi = apiWithFetch(async () => new Response(JSON.stringify({ data: [] })));

describe("ownership scope tabs and filtering", () => {
  test("filterByOwnership partitions All, Yours, and Shared with you accurately", () => {
    const items = [
      { id: "mine", ownedByMe: true },
      { id: "shared", ownedByMe: false },
      { id: "legacy-unset" },
    ];
    expect(filterByOwnership(items, "all").map((x) => x.id)).toEqual([
      "mine",
      "shared",
      "legacy-unset",
    ]);
    expect(filterByOwnership(items, "yours").map((x) => x.id)).toEqual(["mine", "legacy-unset"]);
    expect(filterByOwnership(items, "shared").map((x) => x.id)).toEqual(["shared"]);
  });

  test("OwnershipTabs renders All, Yours, and Shared with you with aria-selected", () => {
    const html = renderToStaticMarkup(<OwnershipTabs value="shared" onChange={noop} />);
    expect(html).toContain(">All<");
    expect(html).toContain(">Yours<");
    expect(html).toContain(">Shared with you<");
    expect(html).toMatch(/aria-selected="true"[^>]*>Shared with you</);
  });

  test("Agents, Prisms, Projects, and Tools all render All / Yours / Shared with you", () => {
    const mineAgent = {
      id: "a1",
      name: "My Custom Agent",
      description: "",
      intendedPurpose: "",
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
      version: 1,
      createdAt: "2026-04-10T00:00:00Z",
      ownedByMe: true,
    } satisfies AgentDto;
    const sharedAgent = {
      ...mineAgent,
      id: "a2",
      name: "Team Shared Agent",
      ownedByMe: false,
    } satisfies AgentDto;

    const agentsYours = renderToStaticMarkup(
      <AgentsList
        agents={{ kind: "ready", data: [mineAgent, sharedAgent] }}
        onRetry={noop}
        onCreate={noop}
        onChat={noop}
        onEdit={noop}
        onDelete={noopAsync}
        initialScope="yours"
      />,
    );
    expect(agentsYours).toContain("My Custom Agent");
    expect(agentsYours).not.toContain("Team Shared Agent");
    expect(agentsYours).toContain("Shared with you");

    const prismsShared = renderToStaticMarkup(
      <PrismsGallery
        prisms={{
          kind: "ready",
          data: [
            {
              id: "p1",
              kind: "html",
              title: "My Page",
              latestVersion: 1,
              createdAt: "2026-04-10T00:00:00Z",
              ownedByMe: true,
            } satisfies PrismDto,
            {
              id: "p2",
              kind: "deck",
              title: "Shared Deck",
              latestVersion: 2,
              createdAt: "2026-04-10T00:00:00Z",
              ownedByMe: false,
            } satisfies PrismDto,
          ],
        }}
        onRetry={noop}
        onOpen={noop}
        onCreate={noopAsync}
        initialScope="shared"
      />,
    );
    expect(prismsShared).toContain("Shared Deck");
    expect(prismsShared).not.toContain("My Page");

    const projectsYours = renderToStaticMarkup(
      <ProjectsView
        projects={[
          {
            id: "pr1",
            name: "My Launch",
            description: "",
            instructions: "",
            createdAt: "2026-04-10T00:00:00Z",
            updatedAt: "2026-04-10T00:00:00Z",
            ownedByMe: true,
          } satisfies ProjectDto,
          {
            id: "pr2",
            name: "Shared Q4",
            description: "",
            instructions: "",
            createdAt: "2026-04-10T00:00:00Z",
            updatedAt: "2026-04-10T00:00:00Z",
            ownedByMe: false,
          } satisfies ProjectDto,
        ]}
        initialScope="yours"
      />,
    );
    expect(projectsYours).toContain("My Launch");
    expect(projectsYours).not.toContain("Shared Q4");
    expect(projectsYours).toContain("Shared with you");

    const toolsHtml = renderToStaticMarkup(<ToolsView api={dummyApi} />);
    expect(toolsHtml).toContain(">All<");
    expect(toolsHtml).toContain(">Yours<");
    expect(toolsHtml).toContain(">Shared with you<");
  });
});

describe("centered creation modals", () => {
  test("NewAgentModal renders centered dialog with AI switch, instructions bar, and Advanced settings", () => {
    const html = renderToStaticMarkup(
      <NewAgentModal
        open
        initialDraft={emptyDraft()}
        onClose={noop}
        onCreate={noopAsync}
        onUseAi={noop}
      />,
    );
    expect(html).toContain("rai-modal");
    expect(html).toContain(">New agent<");
    expect(html).toContain("Set up with AI instead");
    expect(html).toContain('aria-label="Answer length"');
    expect(html).toContain('aria-label="Default model"');
    expect(html).toContain("Advanced settings");
    expect(html).toContain(">Cancel<");
    expect(html).toContain(">Create<");
  });

  test("Connect MCP server and New pipeline open inside centered Modal dialogs", () => {
    const mcpHtml = renderToStaticMarkup(<McpServersPanel api={dummyApi} defaultConnecting />);
    expect(mcpHtml).toContain("rai-modal");
    expect(mcpHtml).toContain(">Connect MCP server<");

    const pipeHtml = renderToStaticMarkup(<PipelinesPanel api={dummyApi} defaultBuilding />);
    expect(pipeHtml).toContain("rai-modal");
    expect(pipeHtml).toContain(">New pipeline<");
  });
});
