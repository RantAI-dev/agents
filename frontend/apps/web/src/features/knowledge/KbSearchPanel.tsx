import type { ChatCitationDto, KbCapabilitiesDto, KbDto } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { failureOf } from "../../lib/resource";
import { CitationViewer } from "./CitationViewer";
import { PassageHits, SearchInsightsStrip } from "./PassageHits";
import { NO_FILTERS, type SearchFilters, type SearchInsights, searchKnowledge } from "./kbSearch";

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

/** Asks one knowledge base the way chat would and shows what it would cite. */
export function KbSearchPanel({
  api,
  kb,
  caps,
}: {
  api: RantaiApi;
  kb: KbDto;
  caps: KbCapabilitiesDto | null;
}) {
  const [search, setSearch] = useState<KbSearchState>(IDLE_SEARCH);
  const [viewer, setViewer] = useState<number | null>(null);
  const temporal = caps?.supportsTemporalSearch === true;

  const run = async () => {
    setSearch((s) => ({ ...s, status: "searching", message: null }));
    try {
      const filters = temporal ? (search.filters ?? NO_FILTERS) : NO_FILTERS;
      const { hits, ...insights } = await searchKnowledge(api, search.query, [kb.id], filters);
      setSearch((s) => ({ ...s, status: "done", hits, insights }));
    } catch (err) {
      setSearch((s) => ({ ...s, status: "error", hits: [], message: failureOf(err).message }));
    }
  };

  return (
    <>
      <KbSearchBar
        state={search}
        onQueryChange={(query) => setSearch((s) => ({ ...s, query }))}
        onSearch={() => void run()}
        onOpen={(hit) => setViewer(hit.index)}
        temporal={temporal}
        onFiltersChange={(filters) => setSearch((s) => ({ ...s, filters }))}
      />
      {viewer !== null && search.hits.length > 0 ? (
        <CitationViewer
          citations={search.hits}
          activeIndex={viewer}
          onSelect={setViewer}
          onClose={() => setViewer(null)}
        />
      ) : null}
    </>
  );
}
