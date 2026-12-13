import type { ChatCitationDto } from "@rantai/api-client";
import { Button, Icon, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useState } from "react";
import "../../styles/citations.css";
import { MarkdownBody, copyText } from "../workspace/MarkdownBody";
import {
  WITHHELD_NOTE,
  WITHHELD_TITLE,
  citedIndices,
  isWithheld,
  orderedSources,
  parseCitedText,
} from "./citations";

interface CitePillProps {
  citation: ChatCitationDto;
  occKey: string;
  open: boolean;
  active: boolean;
  onOpenChange: (open: boolean) => void;
  onOpenSource: (index: number) => void;
}

/** "Copy quote" with a short-lived "Copied" confirmation. */
export function CopyQuoteButton({ text, label = "Copy quote" }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);
  return (
    <Button
      size="sm"
      variant="ghost"
      icon={<Icon name={copied ? "check" : "copy"} size={13} />}
      onClick={() => void copyText(text).then(setCopied)}
    >
      {copied ? "Copied" : label}
    </Button>
  );
}

/** Inline `[N]` superscript; hover/focus previews the passage, click pins it open. */
function CitePill({ citation, occKey, open, active, onOpenChange, onOpenSource }: CitePillProps) {
  const popId = `cite-pop-${occKey}-${citation.index}`;
  const withheld = isWithheld(citation);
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
        className={cx("cite-pill", active && "is-active", withheld && "is-withheld")}
        aria-expanded={open}
        aria-controls={open ? popId : undefined}
        aria-label={
          withheld
            ? `Source ${citation.index}: unavailable`
            : `Source ${citation.index}: ${citation.title}, page ${citation.page}`
        }
        onFocus={() => onOpenChange(true)}
        onClick={() => onOpenChange(!open)}
      >
        {citation.index}
      </button>
      {open && withheld ? (
        <span className="cite-pop" id={popId}>
          <b>{WITHHELD_TITLE}</b>
          <span className="cite-pop__note">{WITHHELD_NOTE}</span>
        </span>
      ) : null}
      {open && !withheld ? (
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
            <CopyQuoteButton text={citation.snippet} />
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

type PillState = [string | null, (update: (cur: string | null) => string | null) => void];

/** One text run with `[N]` markers swapped for pills; each occurrence gets its own DOM id. */
function renderCitedRun(
  text: string,
  citations: readonly ChatCitationDto[],
  [openKey, setOpenKey]: PillState,
  activeSource: number | null,
  onOpenSource: (index: number) => void,
  runPrefix: string,
): ReactNode[] {
  return parseCitedText(text, citations).map((seg, i) => {
    if (seg.kind === "text") return <span key={`t${i.toString()}`}>{seg.text}</span>;
    const index = seg.citation.index;
    const occKey = `${runPrefix}-${i.toString()}`;
    return (
      <CitePill
        key={`c${i.toString()}`}
        citation={seg.citation}
        occKey={occKey}
        open={openKey === occKey}
        active={activeSource === index}
        onOpenChange={(open) => setOpenKey((cur) => (open ? occKey : cur === occKey ? null : cur))}
        onOpenSource={onOpenSource}
      />
    );
  });
}

/** Answer text with live citation pills in place of `[N]` markers. */
export function CitedText({
  text,
  citations,
  activeSource,
  onOpenSource,
  defaultOpenCite = null,
}: CitedTextProps) {
  const initialKey = (() => {
    if (defaultOpenCite === null) return null;
    const idx = parseCitedText(text, citations).findIndex(
      (s) => s.kind === "cite" && s.citation.index === defaultOpenCite,
    );
    return idx >= 0 ? `r0-${idx.toString()}` : null;
  })();
  const pill = useState<string | null>(initialKey);
  return <>{renderCitedRun(text, citations, pill, activeSource, onOpenSource, "r0")}</>;
}

export interface CitedMarkdownProps extends Omit<CitedTextProps, "text"> {
  source: string;
}

/** Markdown answer (headings, lists, tables, code) whose prose runs carry citation pills. */
export function CitedMarkdown({
  source,
  citations,
  activeSource,
  onOpenSource,
  defaultOpenCite = null,
}: CitedMarkdownProps) {
  const pill = useState<string | null>(
    defaultOpenCite !== null ? `default-${defaultOpenCite}` : null,
  );
  let runSeq = 0;
  return (
    <MarkdownBody
      source={source}
      renderText={(run) => {
        const prefix = `m${(runSeq++).toString()}`;
        return renderCitedRun(run, citations, pill, activeSource, onOpenSource, prefix);
      }}
    />
  );
}

export interface SourcesCardProps {
  text: string;
  citations: readonly ChatCitationDto[];
  activeSource: number | null;
  onOpenSource: (index: number) => void;
}

/** Vertical list of cited sources; retrieved-but-uncited passages are labeled honestly. */
export function SourcesCard({ text, citations, activeSource, onOpenSource }: SourcesCardProps) {
  const [showAll, setShowAll] = useState(false);
  const sources = orderedSources(citations);
  const used = citedIndices(text, citations);
  const hasInlineMarkers = used.size > 0;
  const cited = hasInlineMarkers ? sources.filter((s) => used.has(s.index)) : sources;
  const unused = hasInlineMarkers ? sources.filter((s) => !used.has(s.index)) : [];
  const rows = showAll ? sources : cited;
  if (sources.length === 0) return null;
  return (
    <section className="srcs" aria-label={hasInlineMarkers ? "Sources" : "Retrieved context"}>
      <span className="srcs__label">
        {hasInlineMarkers ? "Sources" : "Retrieved context (not cited inline)"}
      </span>
      <ul className="src-list">
        {rows.map((s) =>
          isWithheld(s) ? (
            <li key={s.index} className="src is-withheld">
              <span className="src__n">{s.index}</span>
              <span className="src__t">{WITHHELD_TITLE}</span>
            </li>
          ) : (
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
          ),
        )}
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
