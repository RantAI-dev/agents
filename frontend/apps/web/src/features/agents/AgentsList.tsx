import type { AgentDto } from "@rantai/api-client";
import { Badge, Button, EmptyState, Eyebrow, Icon, Modal, PixelAgentTile } from "@rantai/ui";
import { type ReactNode, useState } from "react";
import {
  type OwnershipScope,
  OwnershipTabs,
  filterByOwnership,
} from "../../components/OwnershipTabs";
import { type Resource, failureCopy, failureOf } from "../../lib/resource";
import {
  type AgentFilter,
  STARTER_TEMPLATES,
  type StarterTemplate,
  agentMeta,
  filterAgents,
  isBuiltInDefaultAgent,
} from "./agentDraft";
import { agentGlyph } from "./aiDraft";

const FILTERS: ReadonlyArray<{ id: AgentFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "published", label: "Published" },
  { id: "drafts", label: "Drafts" },
];

export interface AgentsListProps {
  agents: Resource<AgentDto[]>;
  onRetry: () => void;
  onCreate: (template: StarterTemplate | null) => void;
  onChat: (agent: AgentDto) => void;
  onEdit: (agent: AgentDto) => void;
  onDelete: (agent: AgentDto) => Promise<void>;
  initialFilter?: AgentFilter;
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
  onDelete,
  initialFilter = "all",
  initialQuery = "",
  initialScope = "all",
  chrome = "standalone",
  head,
}: AgentsListProps) {
  const [scope, setScope] = useState<OwnershipScope>(initialScope);
  const [filter, setFilter] = useState<AgentFilter>(initialFilter);
  const [query, setQuery] = useState(initialQuery);
  const [confirming, setConfirming] = useState<AgentDto | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const all = agents.kind === "ready" ? agents.data : [];
  const scoped = filterByOwnership(all, scope);
  const shown = filterAgents(scoped, filter, query);

  const confirmDelete = () => {
    if (!confirming) return;
    setDeleting(true);
    setDeleteError(null);
    onDelete(confirming)
      .then(() => setConfirming(null))
      .catch((err) => setDeleteError(failureOf(err).message))
      .finally(() => setDeleting(false));
  };

  const closeDelete = () => {
    setConfirming(null);
    setDeleteError(null);
  };

  return (
    <section className="ag-page" aria-label="Agents">
      {chrome === "embedded" ? (
        head
      ) : (
        <header className="ag-head">
          <div className="ag-head__title">
            <h1 className="ag-title">Agents</h1>
            {agents.kind === "ready" ? <span className="ag-count">{scoped.length}</span> : null}
          </div>
          <Button
            variant="primary"
            icon={<Icon name="plus" size={15} />}
            onClick={() => onCreate(null)}
          >
            Create agent
          </Button>
        </header>
      )}

      <div className="own-bar">
        <OwnershipTabs value={scope} onChange={setScope} ariaLabel="Filter agents by ownership" />
        <div className="own-bar__right">
          <div className="ag-pills" role="tablist" aria-label="Filter agents">
            {FILTERS.map((f) => (
              <button
                key={f.id}
                type="button"
                role="tab"
                aria-selected={filter === f.id}
                className="ag-pill"
                onClick={() => setFilter(f.id)}
              >
                {f.label}
              </button>
            ))}
          </div>
          <label className="own-search">
            <Icon name="search" size={14} />
            <input
              type="search"
              placeholder="Search agents"
              aria-label="Search agents"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </label>
        </div>
      </div>

      <Eyebrow count={STARTER_TEMPLATES.length}>Start from a template</Eyebrow>
      <div className="ag-templates" aria-label="Start from a template">
        {STARTER_TEMPLATES.map((t) => (
          <button key={t.id} type="button" className="ag-template" onClick={() => onCreate(t)}>
            <PixelAgentTile
              glyph={agentGlyph({ name: t.label, description: t.hint })}
              size="sm"
              variant="neutral"
            />
            <span className="ag-template__text">
              <b>{t.label}</b>
              <span>{t.hint}</span>
            </span>
          </button>
        ))}
      </div>

      {agents.kind === "loading" ? (
        <ul className="ag-grid" aria-busy="true" aria-label="Loading agents">
          {[0, 1, 2].map((i) => (
            <li key={i} className="ag-card ag-card--skeleton" aria-hidden="true">
              <span className="ag-skel ag-skel--title" />
              <span className="ag-skel" />
              <span className="ag-skel ag-skel--short" />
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
            description="Describe one in chat, or start from a template."
            action={
              <Button variant="primary" onClick={() => onCreate(null)}>
                Create agent
              </Button>
            }
          />
        </div>
      ) : shown.length === 0 ? (
        <div className="ag-state">
          <EmptyState icon="search" title="No matching agents" />
        </div>
      ) : (
        <ul className="ag-grid">
          {shown.map((agent) => (
            <AgentCard
              key={agent.id}
              agent={agent}
              onChat={() => onChat(agent)}
              onEdit={() => onEdit(agent)}
              onDelete={() => setConfirming(agent)}
            />
          ))}
        </ul>
      )}

      <Modal open={confirming !== null} onClose={closeDelete} title="Delete agent?">
        <p className="ag-confirm">
          <b>{confirming?.name}</b> and its versions will be removed. Chats that used it stay.
        </p>
        {deleteError ? (
          <p className="ag-error" role="alert">
            {deleteError}
          </p>
        ) : null}
        <div className="ag-confirm__actions">
          <Button onClick={closeDelete}>Cancel</Button>
          <Button variant="danger" disabled={deleting} onClick={confirmDelete}>
            {deleting ? "Deleting…" : "Delete"}
          </Button>
        </div>
      </Modal>
    </section>
  );
}

function AgentCard({
  agent,
  onChat,
  onEdit,
  onDelete,
}: {
  agent: AgentDto;
  onChat: () => void;
  onEdit: () => void;
  onDelete: () => void;
}) {
  const draft = agent.status === "draft";
  const high = agent.riskTier === "high";
  const builtIn = isBuiltInDefaultAgent(agent);
  return (
    <li className="ag-card" data-agent-id={agent.id}>
      <div
        className={
          builtIn || draft || high ? "ag-card__banner ag-card__banner--flag" : "ag-card__banner"
        }
      >
        {builtIn ? <Badge tone="accent">Default</Badge> : null}
        {draft ? (
          <Badge tone="warning" dot>
            Draft
          </Badge>
        ) : null}
        {high ? (
          <Badge tone="danger" dot>
            High risk
          </Badge>
        ) : null}
      </div>
      <div className="ag-card__body">
        <PixelAgentTile glyph={agentGlyph(agent)} src={agent.avatarUrl} />
        <h2 className="ag-card__name">{agent.name}</h2>
        {agent.description ? <p className="ag-card__desc">{agent.description}</p> : null}
        <p className="ag-meta">
          {agentMeta(agent).map((m, i) => (
            <span key={m}>
              {i > 0 ? <span aria-hidden="true"> · </span> : null}
              {m}
            </span>
          ))}
        </p>
      </div>
      <div className="ag-card__foot">
        {builtIn ? null : (
          <Button
            variant="ghost"
            size="sm"
            iconOnly
            aria-label={`Delete ${agent.name}`}
            icon={<Icon name="x" size={15} />}
            onClick={onDelete}
          />
        )}
        <span className="ag-spacer" />
        {agent.publishedVersionId ? (
          <>
            <Button variant="ghost" size="sm" onClick={onEdit}>
              Edit
            </Button>
            <Button variant="primary" size="sm" onClick={onChat}>
              Chat
            </Button>
          </>
        ) : (
          // Chats run the published version, so a draft has nothing to chat with yet.
          <Button variant="primary" size="sm" onClick={onEdit}>
            Continue editing
          </Button>
        )}
      </div>
    </li>
  );
}
