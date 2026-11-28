import type { ChatCitationDto, KbDocumentDto, KbDto } from "@rantai/api-client";
import { Button, EmptyState, Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import "../../styles/knowledge.css";
import { CitationViewer } from "./CitationViewer";
import { KbCollections } from "./KbCollections";
import { AddDocumentPanel, DocumentRows } from "./KbDocuments";
import { PassageHits } from "./PassageHits";
import {
  addDocument,
  createKnowledgeBase,
  removeDocument,
  removeKnowledgeBase,
  replaceKb,
  searchPassages,
} from "./knowledge";

export interface KbSearchState {
  query: string;
  status: "idle" | "searching" | "done" | "error";
  hits: ChatCitationDto[];
  message: string | null;
}

const IDLE_SEARCH: KbSearchState = { query: "", status: "idle", hits: [], message: null };

/** Search & citation test bar: what chat would retrieve and cite for a question. */
export function KbSearchBar({
  state,
  onQueryChange,
  onSearch,
  onOpen,
}: {
  state: KbSearchState;
  onQueryChange: (query: string) => void;
  onSearch: () => void;
  onOpen?: (hit: ChatCitationDto) => void;
}) {
  return (
    <section className="kb-search" aria-label="Search and citation test">
      <form
        className="kb-search__bar"
        onSubmit={(event) => {
          event.preventDefault();
          onSearch();
        }}
      >
        <Icon name="search" size={15} />
        <input
          className="kb-search__input"
          aria-label="Test a question against this knowledge base"
          placeholder="Ask a question to see which passages would be cited"
          value={state.query}
          onChange={(e) => onQueryChange(e.target.value)}
        />
        <Button
          type="submit"
          size="sm"
          variant="secondary"
          disabled={state.query.trim().length === 0 || state.status === "searching"}
        >
          {state.status === "searching" ? "Searching…" : "Search"}
        </Button>
      </form>
      {state.status === "error" && state.message ? (
        <p className="kb-doc__error" role="alert">
          {state.message}
        </p>
      ) : null}
      {state.status === "done" && state.hits.length === 0 ? (
        <p className="kb-note">No passages matched. Try different words.</p>
      ) : null}
      {state.hits.length > 0 ? (
        <PassageHits hits={state.hits} {...(onOpen ? { onOpen } : {})} />
      ) : null}
    </section>
  );
}

function DocumentsPanel({
  api,
  kb,
  onKbChange,
}: {
  api: RantaiApi;
  kb: KbDto;
  onKbChange: (kb: KbDto) => void;
}) {
  const [resource] = useResource((id: string) => api.listKbDocuments(id), kb.id);
  const [docs, setDocs] = useState<KbDocumentDto[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [search, setSearch] = useState<KbSearchState>(IDLE_SEARCH);
  const [viewer, setViewer] = useState<number | null>(null);

  useEffect(() => {
    setDocs(resource.kind === "ready" ? resource.data.data : null);
  }, [resource]);

  const mutate = async <T,>(change: () => Promise<T>): Promise<T | null> => {
    setBusy(true);
    try {
      const out = await change();
      setError(null);
      return out;
    } catch (err) {
      setError(failureOf(err).message);
      return null;
    } finally {
      setBusy(false);
    }
  };

  const runSearch = async () => {
    const query = search.query;
    setSearch((s) => ({ ...s, status: "searching", message: null }));
    try {
      const hits = await searchPassages(api, query, [kb.id]);
      setSearch((s) => ({ ...s, status: "done", hits }));
    } catch (err) {
      setSearch((s) => ({ ...s, status: "error", hits: [], message: failureOf(err).message }));
    }
  };

  const list = docs ?? [];
  return (
    <div className="kb-panel">
      <header className="kb-panel__head">
        <div>
          <h2 className="kb-panel__title">{kb.name}</h2>
          {kb.description ? <p className="kb-panel__desc">{kb.description}</p> : null}
        </div>
        <span className="kb-panel__count">
          {kb.documentCount} {kb.documentCount === 1 ? "document" : "documents"}
        </span>
      </header>
      <KbSearchBar
        state={search}
        onQueryChange={(query) => setSearch((s) => ({ ...s, query }))}
        onSearch={() => void runSearch()}
        onOpen={(hit) => setViewer(hit.index)}
      />
      {resource.kind === "loading" ? <p className="kb-note">Loading documents…</p> : null}
      {resource.kind === "error" ? <p className="kb-note">{failureCopy(resource.reason)}</p> : null}
      {resource.kind === "ready" ? (
        <DocumentRows
          docs={list}
          busy={busy}
          onDelete={(doc) =>
            void mutate(() => removeDocument(api, kb, list, doc.id)).then((out) => {
              if (!out) return;
              setDocs(out.docs);
              onKbChange(out.kb);
            })
          }
        />
      ) : null}
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      <AddDocumentPanel
        busy={busy}
        onAdd={async (draft) => {
          const out = await mutate(() => addDocument(api, kb, list, draft));
          if (!out) return false;
          setDocs(out.docs);
          onKbChange(out.kb);
          return true;
        }}
      />
      {viewer !== null && search.hits.length > 0 ? (
        <CitationViewer
          citations={search.hits}
          activeIndex={viewer}
          onSelect={setViewer}
          onClose={() => setViewer(null)}
        />
      ) : null}
    </div>
  );
}

/** Knowledge bases: collections, their documents, ingest, and a live retrieval test. */
export function KnowledgeView({
  api,
  onAskKnowledge,
}: {
  api: RantaiApi;
  onAskKnowledge?: (kb: KbDto) => void;
}) {
  const [resource] = useResource(() => api.listKbs(), api);
  const [kbs, setKbs] = useState<KbDto[] | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (resource.kind !== "ready") return;
    setKbs(resource.data.data);
    setSelectedId((cur) => cur ?? resource.data.data[0]?.id ?? null);
  }, [resource]);

  const list = kbs ?? [];
  const selected = list.find((k) => k.id === selectedId) ?? null;

  const guard = async (change: () => Promise<void>) => {
    setBusy(true);
    try {
      await change();
      setError(null);
    } catch (err) {
      setError(failureOf(err).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="kb-page">
      <header className="kb-page__head">
        <h1 className="kb-page__title">Knowledge</h1>
        <span className="kb-page__meta">
          {list.length} {list.length === 1 ? "collection" : "collections"}
        </span>
      </header>
      {resource.kind === "loading" ? <p className="kb-note">Loading knowledge bases…</p> : null}
      {resource.kind === "error" ? <p className="kb-note">{failureCopy(resource.reason)}</p> : null}
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      {resource.kind === "ready" ? (
        <div className="kb-layout">
          <KbCollections
            kbs={list}
            selectedId={selectedId}
            busy={busy}
            defaultCreating={list.length === 0}
            onSelect={(kb) => setSelectedId(kb.id)}
            onAsk={onAskKnowledge}
            onCreate={async (draft) => {
              let ok = false;
              await guard(async () => {
                const out = await createKnowledgeBase(api, list, draft);
                setKbs(out.list);
                if (out.created) {
                  setSelectedId(out.created.id);
                  ok = true;
                }
              });
              return ok;
            }}
            onDelete={(kb) =>
              void guard(async () => {
                const next = await removeKnowledgeBase(api, list, kb.id);
                setKbs(next);
                setSelectedId(next[0]?.id ?? null);
              })
            }
          />
          {selected ? (
            <DocumentsPanel
              key={selected.id}
              api={api}
              kb={selected}
              onKbChange={(kb) => setKbs((cur) => replaceKb(cur ?? [], kb))}
            />
          ) : (
            <EmptyState
              icon="doc"
              title="Create a knowledge base"
              description="Add documents, then ask in chat with citations."
            />
          )}
        </div>
      ) : null}
    </div>
  );
}
