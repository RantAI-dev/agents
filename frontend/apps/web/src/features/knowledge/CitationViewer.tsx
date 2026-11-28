import type { ChatCitationDto } from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { useEffect } from "react";
import "../../styles/citations.css";
import { matchesInDocument, orderedSources, stepSource } from "./citations";

export interface CitationViewerProps {
  citations: readonly ChatCitationDto[];
  /** The citation `index` (1-based, as in `[N]`) being shown. */
  activeIndex: number;
  onSelect: (index: number) => void;
  onClose: () => void;
}

/** Slide-over source viewer: the cited passage on its page, with prev/next across sources. */
export function CitationViewer({ citations, activeIndex, onSelect, onClose }: CitationViewerProps) {
  const sources = orderedSources(citations);
  const active = sources.find((s) => s.index === activeIndex) ?? sources[0];
  const position = active ? sources.indexOf(active) : -1;

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  if (!active) return null;
  const matches = matchesInDocument(sources, active);

  return (
    <aside className="src-viewer" aria-label="Source viewer">
      <header className="src-viewer__bar">
        <span className="src-viewer__tile" aria-hidden="true">
          <Icon name="doc" size={14} />
        </span>
        <div className="src-viewer__titles">
          <span className="src-viewer__title">{active.title || active.filename}</span>
          <span className="src-viewer__file rai-mono">{active.filename}</span>
        </div>
        <span className="src-viewer__page">Page {active.page}</span>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Close source viewer"
          icon={<Icon name="x" size={15} />}
          onClick={onClose}
        />
      </header>
      <div className="src-viewer__doc">
        <article className="src-paper">
          <div className="src-paper__head">
            <span>
              {active.filename} · p.{active.page}
            </span>
            <span className="match-pill">
              {matches} {matches === 1 ? "match" : "matches"}
            </span>
          </div>
          <h3 className="src-paper__title">{active.title || active.filename}</h3>
          <blockquote className="src-paper__quote" data-cite={active.index}>
            <span className="src-paper__qnum" aria-hidden="true">
              {active.index}
            </span>
            {active.snippet}
          </blockquote>
        </article>
      </div>
      <footer className="src-viewer__pager">
        <Button
          size="sm"
          variant="ghost"
          icon={<Icon name="chevron-left" size={14} />}
          disabled={position <= 0}
          onClick={() => onSelect(stepSource(sources, active.index, -1))}
        >
          Prev
        </Button>
        <span className="src-viewer__pos" aria-live="polite">
          Source {position + 1} of {sources.length}
        </span>
        <Button
          size="sm"
          variant="ghost"
          disabled={position >= sources.length - 1}
          onClick={() => onSelect(stepSource(sources, active.index, 1))}
        >
          Next
          <Icon name="chevron-right" size={14} />
        </Button>
      </footer>
    </aside>
  );
}
