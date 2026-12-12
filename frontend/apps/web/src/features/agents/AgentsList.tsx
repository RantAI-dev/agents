import type { AgentDto } from "@rantai/api-client";
import {
  Badge,
  Button,
  EmptyState,
  Icon,
  PixelAgentTile,
  SelectMenu,
  Switch,
  cx,
} from "@rantai/ui";
import { type ReactNode, useState } from "react";
import {
  OWNERSHIP_SCOPES,
  type OwnershipScope,
  filterByOwnership,
} from "../../components/OwnershipTabs";
import { type Resource, failureCopy } from "../../lib/resource";
import { DEFAULT_JUST_CHAT_PURPOSE, listSections, searchAgents } from "./agentDraft";
import { agentGlyph } from "./aiDraft";
import type { OffAgents } from "./useOffAgents";
import "./agentsList.css";

const SCOPE_OPTIONS = OWNERSHIP_SCOPES.map((s) => ({
  value: s.id,
  label: s.id === "all" ? "All agents" : s.label,
}));

export interface AgentsListProps {
  agents: Resource<AgentDto[]>;
  onRetry: () => void;
  onCreate: () => void;
  onChat: (agent: AgentDto) => void;
  onEdit: (agent: AgentDto) => void;
  /** The person's own on/off choices; without them (Admin) rows have no switch. */
  off?: OffAgents | null | undefined;
  initialQuery?: string;
  initialScope?: OwnershipScope;
  /** `embedded` replaces the title row with `head`, so the host page owns the heading. */
  chrome?: "standalone" | "embedded";
  head?: ReactNode;
}

export function AgentsList({
  agents,
  onRetry,
  onCreate,
  onChat,
  onEdit,
  off,
  initialQuery = "",
  initialScope = "all",
  chrome = "standalone",
  head,
}: AgentsListProps) {
  const [scope, setScope] = useState<OwnershipScope>(initialScope);
  const [query, setQuery] = useState(initialQuery);
  const all = agents.kind === "ready" ? agents.data : [];
  const { live, drafts } = listSections(searchAgents(filterByOwnership(all, scope), query));
  const unsaved = live.find((a) => a.id === off?.failedId);
  const showAll = () => {
    setScope("all");
    setQuery("");
  };

  return (
    <section className="ag-page ag-page--list" aria-label="Agents">
      {chrome === "embedded" ? (
        head
      ) : (
        <header className="ag-head">
          <h1 className="ag-title">Agents</h1>
          <Button variant="primary" icon={<Icon name="plus" size={15} />} onClick={onCreate}>
            Create agent
          </Button>
        </header>
      )}

      <div className="ag-find">
        <label className="ag-find__search">
          <Icon name="search" size={16} />
          <input
            type="search"
            placeholder="Search agents"
            aria-label="Search agents"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </label>
        <SelectMenu
          className="ag-find__scope"
          value={scope}
          options={SCOPE_OPTIONS}
          onChange={setScope}
          ariaLabel="Show agents"
        />
      </div>

      {unsaved ? (
        <p className="ag-error" role="alert">
          {unsaved.name} wasn't changed. Try again.
        </p>
      ) : null}

      {agents.kind === "loading" ? (
        <ul className="ag-rows" aria-busy="true" aria-label="Loading agents">
          {[0, 1, 2].map((i) => (
            <li key={i} className="ag-row ag-row--skeleton" aria-hidden="true">
              <span className="ag-skel ag-skel--tile" />
              <span className="ag-row__text">
                <span className="ag-skel ag-skel--title" />
                <span className="ag-skel" />
              </span>
            </li>
          ))}
        </ul>
      ) : agents.kind === "error" ? (
        <div className="ag-state">
          <EmptyState
            icon="alert"
            title="Agents didn't load"
            description={failureCopy(agents.reason)}
            action={<Button onClick={onRetry}>Try again</Button>}
          />
        </div>
      ) : all.length === 0 ? (
        <div className="ag-state">
          <EmptyState
            icon="bot"
            title="No agents yet"
            description="Describe a task and an agent is drafted for it."
            action={
              <Button variant="primary" onClick={onCreate}>
                Create agent
              </Button>
            }
          />
        </div>
      ) : live.length + drafts.length === 0 ? (
        <div className="ag-state">
          <EmptyState
            icon="search"
            title="No matching agents"
            action={<Button onClick={showAll}>Show all agents</Button>}
          />
        </div>
      ) : (
        <>
          {live.length > 0 ? (
            <div>
              {off ? (
                <p className="ag-mine" aria-hidden="true">
                  On for me
                </p>
              ) : null}
              <ul className={cx("ag-rows", off && "ag-rows--mine")} aria-label="Published agents">
                {live.map((agent) => (
                  <AgentRow
                    key={agent.id}
                    agent={agent}
                    off={off?.isOff(agent.id)}
                    onOpen={() => onEdit(agent)}
                  >
                    <Button
                      className="ag-row__edit"
                      variant="ghost"
                      size="sm"
                      aria-label={`Edit ${agent.name}`}
                      onClick={() => onEdit(agent)}
                    >
                      Edit
                    </Button>
                    {off?.isOff(agent.id) ? null : (
                      <Button
                        className="ag-row__chat"
                        size="sm"
                        aria-label={`Chat with ${agent.name}`}
                        onClick={() => onChat(agent)}
                      >
                        Chat
                      </Button>
                    )}
                    {off ? (
                      <span className="ag-row__mine">
                        {agent.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE ? (
                          "Always on"
                        ) : (
                          <Switch
                            checked={!off.isOff(agent.id)}
                            label={`${agent.name} on for me`}
                            onCheckedChange={(on) => off.set(agent.id, !on)}
                          />
                        )}
                      </span>
                    ) : null}
                  </AgentRow>
                ))}
              </ul>
            </div>
          ) : null}
          {drafts.length > 0 ? (
            <section className="ag-drafts" aria-labelledby="ag-drafts">
              <h2 id="ag-drafts" className="ag-drafts__title">
                Drafts
              </h2>
              <ul className="ag-rows" aria-labelledby="ag-drafts">
                {drafts.map((agent) => (
                  // Chats run the published version, so a draft has nothing to chat with yet.
                  <AgentRow key={agent.id} agent={agent} heading="h3" onOpen={() => onEdit(agent)}>
                    <Button
                      className="ag-row__edit"
                      size="sm"
                      aria-label={`Continue editing ${agent.name}`}
                      onClick={() => onEdit(agent)}
                    >
                      Continue editing
                    </Button>
                    <Icon name="chevron-right" size={16} className="ag-row__chevron" />
                  </AgentRow>
                ))}
              </ul>
            </section>
          ) : null}
        </>
      )}
    </section>
  );
}

/** One agent. The name opens it, and its hit area covers the whole row. */
function AgentRow({
  agent,
  heading: Heading = "h2",
  off = false,
  onOpen,
  children,
}: {
  agent: AgentDto;
  heading?: "h2" | "h3";
  off?: boolean | undefined;
  onOpen: () => void;
  children: ReactNode;
}) {
  return (
    <li className={cx("ag-row", off && "ag-row--off")} data-agent-id={agent.id}>
      <PixelAgentTile glyph={agentGlyph(agent)} src={agent.avatarUrl} />
      <div className="ag-row__text">
        <Heading className="ag-row__name">
          <button type="button" className="ag-row__open" onClick={onOpen}>
            {agent.name}
          </button>
          {agent.riskTier === "high" ? <Badge tone="danger">High risk</Badge> : null}
        </Heading>
        {agent.description ? <p className="ag-row__desc">{agent.description}</p> : null}
      </div>
      <div className="ag-row__actions">{children}</div>
    </li>
  );
}
