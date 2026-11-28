import type { ChatCitationDto } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { useState } from "react";
import "../../styles/citations.css";
import { citedIndices, orderedSources, parseCitedText } from "./citations";

interface CitePillProps {
  citation: ChatCitationDto;
  open: boolean;
  active: boolean;
  onOpenChange: (open: boolean) => void;
  onOpenSource: (index: number) => void;
}

/** Inline `[N]` superscript; hover/focus previews the passage, click pins it open. */
function CitePill({ citation, open, active, onOpenChange, onOpenSource }: CitePillProps) {
  const popId = `cite-pop-${citation.docId}-${citation.index}`;
  return (
    <span
      className="cite"
      onMouseEnter={() => onOpenChange(true)}
      onMouseLeave={() => onOpenChange(false)}
      onKeyDown={(event) => {
        if (event.key === "Escape") onOpenChange(false);
      }}
    >
      <button
        type="button"
        className={cx("cite-pill", active && "is-active")}
        aria-expanded={open}
        aria-controls={open ? popId : undefined}
        aria-label={`Source ${citation.index}: ${citation.title}, page ${citation.page}`}
        onFocus={() => onOpenChange(true)}
        onClick={() => onOpenChange(!open)}
      >
        {citation.index}
      </button>
      {open ? (
        <span className="cite-pop" id={popId}>
          <span className="cite-pop__head">
            <span className="cite-pop__tile" aria-hidden="true">
              <Icon name="doc" size={13} />
            </span>
            <b className="cite-pop__title">{citation.title || citation.filename}</b>
            <span className="cite-pop__page rai-mono">p.{citation.page}</span>
          </span>
          <q className="cite-pop__quote">{citation.snippet}</q>
          <span className="cite-pop__actions">
            <Button
              size="sm"
              variant="secondary"
              icon={<Icon name="external" size={13} />}
              onClick={() => {
                onOpenChange(false);
                onOpenSource(citation.index);
              }}
            >
              Open source
            </Button>
          </span>
        </span>
      ) : null}
    </span>
  );
}

export interface CitedTextProps {
  text: string;
  citations: readonly ChatCitationDto[];
  activeSource: number | null;
  onOpenSource: (index: number) => void;
  /** Initially previewed marker (tests, deep links). */
  defaultOpenCite?: number | null;
}

/** Answer text with live citation pills in place of `[N]` markers. */
export function CitedText({
  text,
  citations,
  activeSource,
  onOpenSource,
  defaultOpenCite = null,
}: CitedTextProps) {
  const [openCite, setOpenCite] = useState<number | null>(defaultOpenCite);
  const segments = parseCitedText(text, citations);
  return (
    <>
      {segments.map((seg, i) => {
        if (seg.kind === "text") return <span key={`t${i.toString()}`}>{seg.text}</span>;
        const index = seg.citation.index;
        return (
          <CitePill
            key={`c${i.toString()}`}
            citation={seg.citation}
            open={openCite === index}
            active={activeSource === index}
            onOpenChange={(open) =>
              setOpenCite((cur) => (open ? index : cur === index ? null : cur))
            }
            onOpenSource={onOpenSource}
          />
        );
      })}
    </>
  );
}

export interface SourcesCardProps {
  text: string;
  citations: readonly ChatCitationDto[];
  activeSource: number | null;
  onOpenSource: (index: number) => void;
}

/** Vertical list of cited sources; retrieved-but-unused passages fold into one quiet line. */
export function SourcesCard({ text, citations, activeSource, onOpenSource }: SourcesCardProps) {
  const [showAll, setShowAll] = useState(false);
  const sources = orderedSources(citations);
  const used = citedIndices(text, citations);
  // With no inline markers at all, every retrieved source is treated as cited.
  const cited = used.size === 0 ? sources : sources.filter((s) => used.has(s.index));
  const unused = sources.filter((s) => !cited.includes(s));
  const rows = showAll ? sources : cited;
  if (sources.length === 0) return null;
  return (
    <section className="srcs" aria-label="Sources">
      <span className="srcs__label">Sources</span>
      <ul className="src-list">
        {rows.map((s) => (
          <li key={s.index}>
            <button
              type="button"
              className="src"
              aria-current={activeSource === s.index ? "true" : undefined}
              onClick={() => onOpenSource(s.index)}
            >
              <span className="src__n">{s.index}</span>
              <span className="src__m">
                <span className="src__t">{s.title || s.filename}</span>
                <span className="src__pg">p.{s.page}</span>
              </span>
              <Icon name="chevron-right" size={14} className="src__go" />
            </button>
          </li>
        ))}
        {unused.length > 0 && !showAll ? (
          <li>
            <button type="button" className="src-more" onClick={() => setShowAll(true)}>
              {unused.length} more {unused.length === 1 ? "was" : "were"} searched but not used
              <Icon name="chevron-down" size={14} />
            </button>
          </li>
        ) : null}
      </ul>
    </section>
  );
}
