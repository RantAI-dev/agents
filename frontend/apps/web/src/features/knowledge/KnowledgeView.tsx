import type { ChatCitationDto, KbCapabilitiesDto, KbDocumentDto, KbDto } from "@rantai/api-client";
import { Button, EmptyState, Icon, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureCopy, failureOf, useResource } from "../../lib/resource";
import "../../styles/knowledge.css";
import "../../styles/kbStatus.css";
import { CitationViewer } from "./CitationViewer";
import { DocumentInspector } from "./DocumentInspector";
import { KbCollections } from "./KbCollections";
import { KbCorpusPanel } from "./KbCorpusPanel";
import { AddDocumentPanel, type DocSubmission, DocumentRows } from "./KbDocuments";
import { KbShareModal } from "./KbShareModal";
import { PassageHits, SearchInsightsStrip } from "./PassageHits";
import { NO_FILTERS, type SearchFilters, type SearchInsights, searchKnowledge } from "./kbSearch";
import { acceptFor, patchDoc, retryDocument, uploadDocument } from "./kbUpload";
import {
  addDocument,
  createKnowledgeBase,
  removeDocument,
  removeKnowledgeBase,
  replaceKb,
} from "./knowledge";
import { useKbJobs } from "./useKbJobs";

export interface KbSearchState {
  query: string;
  status: "idle" | "searching" | "done" | "error";
  hits: ChatCitationDto[];
  message: string | null;
  /** Confidence, degrades and version warnings from the last search. */
  insights?: SearchInsights;
  filters?: SearchFilters;
}

const IDLE_SEARCH: KbSearchState = { query: "", status: "idle", hits: [], message: null };

/** As-of date and version history, shown only when the engine supports temporal search. */
export function TemporalFilters({
  filters,
  onChange,
  defaultOpen = false,
}: {
  filters: SearchFilters;
  onChange: (filters: SearchFilters) => void;
  defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen || Boolean(filters.asOf) || filters.includeHistory);
  return (
    <div className={cx("kb-filters", open && "is-open")}>
      <button
        type="button"
        className="kb-ver__toggle"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
      >
        <Icon name="history" size={13} />
        Point in time
        {!open && (filters.asOf || filters.includeHistory) ? (
          <span className="kb-ver__count">on</span>
        ) : null}
      </button>
      {open ? (
        <div className="kb-filters__row">
          <label className="kb-filters__field">
            <span>As of</span>
            <input
              className="field__input"
              type="date"
              value={filters.asOf}
              onChange={(e) => onChange({ ...filters, asOf: e.target.value })}
            />
          </label>
          <label className="kb-filters__check">
            <input
              type="checkbox"
              checked={filters.includeHistory}
              onChange={(e) => onChange({ ...filters, includeHistory: e.target.checked })}
            />
            Include version history
          </label>
        </div>
      ) : null}
    </div>
  );
}

/** Search & citation test bar: what chat would retrieve and cite for a question. */
export function KbSearchBar({
  state,
  onQueryChange,
  onSearch,
  onOpen,
  temporal = false,
  onFiltersChange,
}: {
  state: KbSearchState;
  onQueryChange: (query: string) => void;
  onSearch: () => void;
  onOpen?: (hit: ChatCitationDto) => void;
  /** The engine supports `asOf` / `includeHistory`. */
  temporal?: boolean;
  onFiltersChange?: (filters: SearchFilters) => void;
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
      {temporal && onFiltersChange ? (
        <TemporalFilters filters={state.filters ?? NO_FILTERS} onChange={onFiltersChange} />
      ) : null}
      {state.status === "error" && state.message ? (
        <p className="kb-doc__error" role="alert">
          {state.message}
        </p>
      ) : null}
      {state.status === "done" && state.insights ? (
        <SearchInsightsStrip insights={state.insights} />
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
  caps,
  onKbChange,
}: {
  api: RantaiApi;
  kb: KbDto;
  caps: KbCapabilitiesDto | null;
  onKbChange: (kb: KbDto) => void;
}) {
  const [resource] = useResource((id: string) => api.listKbDocuments(id), kb.id);
  const [docs, setDocs] = useState<KbDocumentDto[] | null>(null);
  const [docCursor, setDocCursor] = useState<string | null>(null);
  const [docQuery, setDocQuery] = useState("");
  const [uploadProgress, setUploadProgress] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [search, setSearch] = useState<KbSearchState>(IDLE_SEARCH);
  const [viewer, setViewer] = useState<number | null>(null);
  const [inspecting, setInspecting] = useState<KbDocumentDto | null>(null);
  const [showCorpus, setShowCorpus] = useState(false);
  const jobs = useKbJobs(api, kb, docs, (settled) =>
    setDocs((cur) => (cur ? patchDoc(cur, settled.id, settled) : cur)),
  );

  useEffect(() => {
    setDocs(resource.kind === "ready" ? resource.data.data : null);
    setDocCursor(resource.kind === "ready" ? (resource.data.nextCursor ?? null) : null);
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
      const { hits, ...insights } = await searchKnowledge(
        api,
        query,
        [kb.id],
        caps?.supportsTemporalSearch ? (search.filters ?? NO_FILTERS) : NO_FILTERS,
      );
      setSearch((s) => ({ ...s, status: "done", hits, insights }));
    } catch (err) {
      setSearch((s) => ({ ...s, status: "error", hits: [], message: failureOf(err).message }));
    }
  };

  const list = docs ?? [];
  const docNeedle = docQuery.trim().toLowerCase();
  const visibleDocs = docNeedle
    ? list.filter((d) =>
        `${d.title} ${d.filename} ${d.status} ${d.docKey ?? ""}`.toLowerCase().includes(docNeedle),
      )
    : list;

  const loadMoreDocs = async () => {
    if (!docCursor || busy) return;
    await mutate(async () => {
      const page = await api.listKbDocuments(kb.id, docCursor);
      setDocs((cur) => {
        const base = cur ?? [];
        const seen = new Set(base.map((d) => d.id));
        return [...base, ...page.data.filter((d) => !seen.has(d.id))];
      });
      setDocCursor(page.nextCursor ?? null);
    });
  };

  return (
    <div className="kb-panel">
      <header className="kb-panel__head">
        <div>
          <h2 className="kb-panel__title">{kb.name}</h2>
          {kb.description ? <p className="kb-panel__desc">{kb.description}</p> : null}
        </div>
        <div className="kb-col__acts">
          <Button
            size="sm"
            variant={showCorpus ? "secondary" : "ghost"}
            onClick={() => setShowCorpus((cur) => !cur)}
          >
            {showCorpus ? "Hide diagnostics" : "Diagnostics & connectors"}
          </Button>
          <span className="kb-panel__count">
            {kb.documentCount} {kb.documentCount === 1 ? "document" : "documents"}
          </span>
        </div>
      </header>
      {showCorpus ? (
        <KbCorpusPanel
          api={api}
          kb={kb}
          onDocumentsChanged={() => {
            void api.listKbDocuments(kb.id).then((page) => {
              setDocs(page.data);
              setDocCursor(page.nextCursor ?? null);
            });
          }}
        />
      ) : null}
      <KbSearchBar
        state={search}
        onQueryChange={(query) => setSearch((s) => ({ ...s, query }))}
        onSearch={() => void runSearch()}
        onOpen={(hit) => setViewer(hit.index)}
        temporal={caps?.supportsTemporalSearch === true}
        onFiltersChange={(filters) => setSearch((s) => ({ ...s, filters }))}
      />
      {list.length > 3 ? (
        <label className="kb-filter">
          <Icon name="search" size={13} />
          <input
            type="search"
            aria-label="Filter documents"
            placeholder="Filter documents by title, filename, or status…"
            value={docQuery}
            onChange={(e) => setDocQuery(e.target.value)}
          />
        </label>
      ) : null}
      {resource.kind === "loading" ? <p className="kb-note">Loading documents…</p> : null}
      {resource.kind === "error" ? <p className="kb-note">{failureCopy(resource.reason)}</p> : null}
      {resource.kind === "ready" ? (
        <>
          <DocumentRows
            docs={visibleDocs}
            busy={busy}
            jobs={jobs}
            onInspect={setInspecting}
            onRetry={(doc) =>
              void mutate(() => retryDocument(api, kb, list, doc)).then((out) => {
                if (out) setDocs(out);
              })
            }
            onDelete={(doc) =>
              void mutate(() => removeDocument(api, kb, list, doc.id)).then((out) => {
                if (!out) return;
                setDocs(out.docs);
                onKbChange(out.kb);
              })
            }
          />
          {docCursor ? (
            <Button size="sm" variant="ghost" disabled={busy} onClick={() => void loadMoreDocs()}>
              Load more documents
            </Button>
          ) : null}
        </>
      ) : null}
      {uploadProgress ? <p className="kb-note">{uploadProgress}</p> : null}
      {error ? (
        <p className="kb-doc__error" role="alert">
          {error}
        </p>
      ) : null}
      {kb.canEdit === false ? (
        <p className="kb-note">You have view-only access to this knowledge base.</p>
      ) : (
        <AddDocumentPanel
          busy={busy}
          accept={acceptFor(caps)}
          {...(caps ? { formatCount: caps.extensions.length } : {})}
          {...(caps?.maxFileBytes ? { maxFileBytes: caps.maxFileBytes } : {})}
          onAdd={async (submission: DocSubmission) => {
            if (submission.kind === "upload") {
              let curDocs = list;
              let curKb = kb;
              const total = submission.files.length;
              let succeeded = 0;
              for (let idx = 0; idx < total; idx += 1) {
                const file = submission.files[idx];
                if (!file) continue;
                if (total > 1) setUploadProgress(`Uploading ${idx + 1} of ${total}: ${file.name}…`);
                const out = await mutate(() =>
                  uploadDocument(
                    api,
                    curKb,
                    curDocs,
                    file,
                    total === 1 ? submission.title : "",
                    submission.version,
                    caps?.maxFileBytes,
                  ),
                );
                if (out) {
                  curDocs = out.docs;
                  curKb = out.kb;
                  succeeded += 1;
                  setDocs(curDocs);
                  onKbChange(curKb);
                }
              }
              setUploadProgress(null);
              return succeeded > 0;
            }
            const out = await mutate(() =>
              addDocument(api, kb, list, submission.draft, submission.version),
            );
            if (!out) return false;
            setDocs(out.docs);
            onKbChange(out.kb);
            return true;
          }}
        />
      )}
      {viewer !== null && search.hits.length > 0 ? (
        <CitationViewer
          citations={search.hits}
          activeIndex={viewer}
          onSelect={setViewer}
          onClose={() => setViewer(null)}
        />
      ) : null}
      {inspecting ? (
        <DocumentInspector
          api={api}
          kbId={kb.id}
          doc={inspecting}
          onClose={() => setInspecting(null)}
        />
      ) : null}
    </div>
  );
}

/** Knowledge bases: collections, their documents, ingest, and a live retrieval test. */
export function KnowledgeView({
  api,
  onAskKnowledge,
  chrome = "standalone",
  renderHead,
}: {
  api: RantaiApi;
  onAskKnowledge?: (kb: KbDto) => void;
  /** `embedded` drops the page title so a host page (Admin) can own the header. */
  chrome?: "standalone" | "embedded";
  /** Host header when embedded; receives the "new knowledge base" action. */
  renderHead?: (create: () => void) => ReactNode;
}) {
  const [resource] = useResource(() => api.listKbs(), api);
  const [capsResource] = useResource(() => api.getKbCapabilities(), api);
  const caps = capsResource.kind === "ready" ? capsResource.data : null;
  const [kbs, setKbs] = useState<KbDto[] | null>(null);
  const [kbCursor, setKbCursor] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [sharingKb, setSharingKb] = useState<KbDto | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Only the embedded host drives the create form; standalone keeps the strip's own button.
  const [creating, setCreating] = useState<boolean | null>(null);
  const embedded = chrome === "embedded";

  useEffect(() => {
    if (resource.kind !== "ready") return;
    setKbs(resource.data.data);
    setKbCursor(resource.data.nextCursor ?? null);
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
      {embedded ? (
        renderHead?.(() => setCreating(true))
      ) : (
        <header className="kb-page__head">
          <h1 className="kb-page__title">Knowledge</h1>
          <span className="kb-page__meta">
            {list.length} {list.length === 1 ? "collection" : "collections"}
          </span>
        </header>
      )}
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
            {...(embedded
              ? { creating: creating ?? list.length === 0, onCreatingChange: setCreating }
              : {})}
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
            onRename={async (kb, draft) => {
              let ok = false;
              await guard(async () => {
                const updated = await api.updateKb(kb.id, {
                  name: draft.name.trim(),
                  description: draft.description.trim(),
                });
                setKbs((cur) => replaceKb(cur ?? [], updated));
                ok = true;
              });
              return ok;
            }}
            onShare={(kb) => setSharingKb(kb)}
            onDelete={(kb) =>
              void guard(async () => {
                const next = await removeKnowledgeBase(api, list, kb.id);
                setKbs(next);
                setSelectedId(next[0]?.id ?? null);
              })
            }
            hasMore={Boolean(kbCursor)}
            onLoadMore={() => {
              if (!kbCursor || busy) return;
              void guard(async () => {
                const page = await api.listKbs(kbCursor);
                setKbs((cur) => {
                  const base = cur ?? [];
                  const seen = new Set(base.map((k) => k.id));
                  return [...base, ...page.data.filter((k) => !seen.has(k.id))];
                });
                setKbCursor(page.nextCursor ?? null);
              });
            }}
          />
          {selected ? (
            <DocumentsPanel
              key={selected.id}
              api={api}
              kb={selected}
              caps={caps}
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
      {sharingKb ? (
        <KbShareModal
          api={api}
          kb={sharingKb}
          onClose={() => setSharingKb(null)}
          onChanged={() => {
            void api.listKbs().then((page) => setKbs(page.data));
          }}
        />
      ) : null}
    </div>
  );
}
