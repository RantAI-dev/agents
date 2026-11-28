import type { ChatCitationDto, ProjectDto } from "@rantai/api-client";
import { Icon, type IconName } from "@rantai/ui";
import { useEffect, useMemo, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf, useResource } from "../../lib/resource";
import "../../styles/knowledge.css";
import { PassageHits } from "../knowledge/PassageHits";
import { searchPassages } from "../knowledge/knowledge";
import type { NavItem, RecentChat } from "../workspace/data";
import {
  KB_DEBOUNCE_MS,
  type ResultKind,
  type SearchResult,
  filterAll,
  groupResults,
  shouldSearchKb,
} from "./search";

export type SearchDestination = NavItem["id"];

export interface SearchViewProps {
  api: RantaiApi;
  recents: readonly RecentChat[];
  projects: readonly ProjectDto[];
  onOpenChat: (chatId: string) => void;
  onNavigate: (destination: SearchDestination, id?: string) => void;
  /** Starting query (tests, deep links). */
  defaultQuery?: string;
}

const KIND_ICON: Record<ResultKind, IconName> = {
  chat: "history",
  agent: "bot",
  project: "projects",
  prism: "prism",
};

const KIND_DEST: Record<Exclude<ResultKind, "chat">, SearchDestination> = {
  agent: "agents",
  project: "projects",
  prism: "prisms",
};

export type KbHitsState =
  | { kind: "idle" }
  | { kind: "searching" }
  | { kind: "done"; hits: ChatCitationDto[] }
  | { kind: "error"; message: string };

export function ResultGroups({
  results,
  onOpen,
}: {
  results: readonly SearchResult[];
  onOpen: (result: SearchResult) => void;
}) {
  return (
    <>
      {groupResults(results).map((g) => (
        <section key={g.kind} className="sr-group" aria-label={g.label}>
          <span className="kb-eyebrow">
            {g.label} <span className="sr-group__n">{g.items.length}</span>
          </span>
          <ul className="sr-list">
            {g.items.map((r) => (
              <li key={`${r.kind}-${r.id}`}>
                <button type="button" className="sr-row" onClick={() => onOpen(r)}>
                  <span className="kb-col__tile" aria-hidden="true">
                    <Icon name={KIND_ICON[r.kind]} size={14} />
                  </span>
                  <span className="kb-col__meta">
                    <span className="kb-col__name">{r.title}</span>
                    {r.detail ? <span className="kb-col__desc">{r.detail}</span> : null}
                  </span>
                  <Icon name="chevron-right" size={14} />
                </button>
              </li>
            ))}
          </ul>
        </section>
      ))}
    </>
  );
}

export function KnowledgeHits({
  state,
  onOpen,
}: {
  state: KbHitsState;
  onOpen: (hit: ChatCitationDto) => void;
}) {
  if (state.kind === "idle") return null;
  return (
    <section className="sr-group" aria-label="Knowledge">
      <span className="kb-eyebrow">
        Knowledge
        {state.kind === "done" ? <span className="sr-group__n"> {state.hits.length}</span> : null}
      </span>
      {state.kind === "searching" ? <p className="kb-note">Searching knowledge…</p> : null}
      {state.kind === "error" ? <p className="kb-doc__error">{state.message}</p> : null}
      {state.kind === "done" && state.hits.length === 0 ? (
        <p className="kb-note">No passages matched.</p>
      ) : null}
      {state.kind === "done" && state.hits.length > 0 ? (
        <PassageHits hits={state.hits} onOpen={onOpen} />
      ) : null}
    </section>
  );
}

/** One search across chats, agents, projects, prisms and knowledge passages. */
export function SearchView({
  api,
  recents,
  projects,
  onOpenChat,
  onNavigate,
  defaultQuery = "",
}: SearchViewProps) {
  const [query, setQuery] = useState(defaultQuery);
  const [agents] = useResource(() => api.listAgents(), api);
  const [prisms] = useResource(() => api.listPrisms(), api);
  const [kb, setKb] = useState<KbHitsState>({ kind: "idle" });
  const seq = useRef(0);

  const results = useMemo(
    () =>
      filterAll(query, {
        recents,
        projects,
        agents: agents.kind === "ready" ? agents.data.data : [],
        prisms: prisms.kind === "ready" ? prisms.data.data : [],
      }),
    [query, recents, projects, agents, prisms],
  );

  const runKb = (q: string) => {
    seq.current += 1;
    const mine = seq.current;
    if (!shouldSearchKb(q)) {
      setKb({ kind: "idle" });
      return;
    }
    setKb({ kind: "searching" });
    searchPassages(api, q).then(
      (hits) => {
        if (seq.current === mine) setKb({ kind: "done", hits });
      },
      (err: unknown) => {
        if (seq.current === mine) setKb({ kind: "error", message: failureOf(err).message });
      },
    );
  };
  const runKbRef = useRef(runKb);
  runKbRef.current = runKb;

  useEffect(() => {
    const t = setTimeout(() => runKbRef.current(query), KB_DEBOUNCE_MS);
    return () => clearTimeout(t);
  }, [query]);

  const open = (r: SearchResult) => {
    if (r.kind === "chat") onOpenChat(r.id);
    else onNavigate(KIND_DEST[r.kind], r.id);
  };

  const empty =
    query.trim().length > 0 && results.length === 0 && kb.kind === "done" && kb.hits.length === 0;

  return (
    <div className="kb-page sr-page">
      <header className="kb-page__head">
        <h1 className="kb-page__title">Search</h1>
      </header>
      <form
        className="kb-search__bar sr-bar"
        onSubmit={(event) => {
          event.preventDefault();
          runKb(query);
        }}
      >
        <Icon name="search" size={16} />
        <input
          type="search"
          className="kb-search__input"
          aria-label="Search chats, agents, projects, prisms and knowledge"
          placeholder="Search chats, agents, projects, prisms and knowledge"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </form>
      {query.trim().length === 0 ? (
        <p className="kb-note">Type to search everything you can open.</p>
      ) : null}
      <ResultGroups results={results} onOpen={open} />
      <KnowledgeHits state={kb} onOpen={(hit) => onNavigate("knowledge", hit.kbId)} />
      {empty ? <p className="kb-note">Nothing matched “{query.trim()}”.</p> : null}
    </div>
  );
}
