import {
  ApiRequestError,
  type ChatCitationDto,
  type EvidenceDetailDto,
  type KbDocumentDetailDto,
} from "@rantai/api-client";
import { Button, Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import "../../styles/citations.css";
import { Glyph } from "../workspace/glyphs";
import { CopyQuoteButton } from "./CitedAnswer";
import {
  WITHHELD_NOTE,
  WITHHELD_TITLE,
  clampPage,
  documentText,
  highlightPassage,
  isWithheld,
  matchesInDocument,
  orderedSources,
  stepSource,
  textFilename,
} from "./citations";

export type DocumentLoader = Pick<RantaiApi, "getKbDocument"> &
  Partial<Pick<RantaiApi, "getEvidence">>;

export interface CitationViewerProps {
  citations: readonly ChatCitationDto[];
  /** The citation `index` (1-based, as in `[N]`) being shown. */
  activeIndex: number;
  onSelect: (index: number) => void;
  onClose: () => void;
  /** Loads the full document; without it (SSR, tests) the viewer shows the cited passage only. */
  api?: DocumentLoader | undefined;
  /** The server refused this document: whatever else shows a quote of it must drop it. */
  onDenied?: ((docId: string) => void) | undefined;
}

type DocState =
  | { kind: "loading" }
  | { kind: "ready"; doc: KbDocumentDetailDto }
  /** The server refused: what this screen already holds must go too. */
  | { kind: "denied" }
  | { kind: "failed" };

function refused(err: unknown): boolean {
  return err instanceof ApiRequestError && (err.status === 403 || err.status === 404);
}

/** Saves `text` as a local `.txt` file through a temporary object URL. */
export function downloadText(filename: string, text: string): void {
  if (typeof document === "undefined" || typeof URL.createObjectURL !== "function") return;
  const url = URL.createObjectURL(new Blob([text], { type: "text/plain;charset=utf-8" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 0);
}

/**
 * The full document of a source. Nothing is kept once the viewer moves to another document: coming
 * back asks the server again, because access may have ended in between.
 */
function useDocument(api: DocumentLoader | undefined, citation: ChatCitationDto | undefined) {
  const kbId = citation?.kbId;
  const docId = citation?.docId;
  const key = `${kbId}/${docId}`;
  const [loaded, setLoaded] = useState<{ key: string; state: DocState } | null>(null);

  useEffect(() => {
    setLoaded(null);
    if (!api || !kbId || !docId) return;
    let alive = true;
    const settle = (state: DocState) => {
      if (alive) setLoaded({ key: `${kbId}/${docId}`, state });
    };
    api.getKbDocument(kbId, docId).then(
      (doc) => settle({ kind: "ready", doc }),
      (err) => settle({ kind: refused(err) ? "denied" : "failed" }),
    );
    return () => {
      alive = false;
    };
  }, [api, kbId, docId]);

  if (!api || !citation) return null;
  const loading: DocState = { kind: "loading" };
  return loaded?.key === key ? loaded.state : loading;
}

export interface DocumentPagesProps {
  doc: Pick<KbDocumentDetailDto, "pages" | "contentText">;
  citation: ChatCitationDto;
  page: number;
  onPage: (page: number) => void;
}

/** One page of the stored document, the cited passage marked in brand blue where it occurs. */
export function DocumentPages({ doc, citation, page, onPage }: DocumentPagesProps) {
  const pages = doc.pages.length > 0 ? doc.pages : [doc.contentText];
  const current = clampPage(page, pages.length);
  const text = pages[current - 1] ?? "";
  const hit = highlightPassage(text, citation.snippet);
  const previewShort = citation.page > pages.length;
  const onCitedPage = current === clampPage(citation.page, pages.length);

  return (
    <>
      {previewShort ? (
        <p className="kb-note">
          Showing preview excerpt — cited passage is on page {citation.page}.
        </p>
      ) : null}
      {onCitedPage && !hit ? (
        <blockquote className="src-paper__quote" data-cite={citation.index}>
          <span className="src-paper__qnum" aria-hidden="true">
            {citation.index}
          </span>
          {citation.snippet}
        </blockquote>
      ) : null}
      <div className="src-paper__text">
        {hit ? (
          <>
            {hit.before}
            <mark className="src-paper__mark" data-cite={citation.index}>
              <span className="src-paper__qnum" aria-hidden="true">
                {citation.index}
              </span>
              {hit.match}
            </mark>
            {hit.after}
          </>
        ) : (
          text
        )}
      </div>
      <nav className="src-pages" aria-label="Document pages">
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Previous page"
          icon={<Icon name="chevron-left" size={14} />}
          disabled={current <= 1}
          onClick={() => onPage(current - 1)}
        />
        <span className="src-pages__pos" aria-live="polite">
          Page {current} of {pages.length}
        </span>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Next page"
          icon={<Icon name="chevron-right" size={14} />}
          disabled={current >= pages.length}
          onClick={() => onPage(current + 1)}
        />
        {onCitedPage ? null : (
          <Button size="sm" variant="ghost" onClick={() => onPage(citation.page)}>
            Back to p.{citation.page}
          </Button>
        )}
      </nav>
    </>
  );
}

/** Split-pane source viewer: the cited passage in its full document, with prev/next sources. */
export function CitationViewer({
  citations,
  activeIndex,
  onSelect,
  onClose,
  api,
  onDenied,
}: CitationViewerProps) {
  const sources = orderedSources(citations);
  const active = sources.find((s) => s.index === activeIndex) ?? sources[0];
  const position = active ? sources.indexOf(active) : -1;
  const docState = useDocument(api, active && !isWithheld(active) ? active : undefined);
  const [evidence, setEvidence] = useState<EvidenceDetailDto | null>(null);
  const [evidenceDenied, setEvidenceDenied] = useState(false);
  const [page, setPage] = useState(active?.page ?? 1);

  useEffect(() => {
    const evId = active?.evidenceId;
    setEvidence(null);
    setEvidenceDenied(false);
    if (!evId || !api?.getEvidence) return;
    let alive = true;
    api
      .getEvidence(evId)
      .then((res) => {
        if (alive) setEvidence(res);
      })
      .catch((err) => {
        if (alive) setEvidenceDenied(refused(err));
      });
    return () => {
      alive = false;
    };
  }, [api, active?.evidenceId]);

  const deniedDoc = evidenceDenied || docState?.kind === "denied" ? active?.docId : undefined;
  useEffect(() => {
    if (deniedDoc) onDenied?.(deniedDoc);
  }, [deniedDoc, onDenied]);

  // Each newly opened source starts on its own cited page.
  const activeKey = active ? `${active.docId}:${active.index}` : "";
  const [pageFor, setPageFor] = useState(activeKey);
  if (pageFor !== activeKey) {
    setPageFor(activeKey);
    setPage(active?.page ?? 1);
  }

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  if (!active) return null;
  const withheld = isWithheld(active) || evidenceDenied || docState?.kind === "denied";
  const matches = matchesInDocument(sources, active);
  const doc = !withheld && docState?.kind === "ready" ? docState.doc : null;
  const pageCount = doc ? Math.max(1, doc.pages.length) : 0;
  const shownPage = doc ? clampPage(page, pageCount) : active.page;

  return (
    <aside className="src-viewer" aria-label="Source viewer">
      <header className="src-viewer__bar">
        <span className="src-viewer__tile" aria-hidden="true">
          <Icon name="doc" size={14} />
        </span>
        <div className="src-viewer__titles">
          <span className="src-viewer__title">
            {withheld ? WITHHELD_TITLE : active.title || active.filename}
          </span>
          {withheld ? null : <span className="src-viewer__file rai-mono">{active.filename}</span>}
        </div>
        {withheld ? null : (
          <span className="src-viewer__page">
            {doc
              ? active.page <= pageCount
                ? `Page ${shownPage} of ${pageCount}`
                : `Cited p.${active.page}`
              : `Page ${active.page}`}
          </span>
        )}
        {doc ? (
          <Button
            size="sm"
            variant="ghost"
            iconOnly
            aria-label="Download document"
            icon={<Glyph name="download" size={15} />}
            onClick={() => downloadText(textFilename(doc.filename), documentText(doc))}
          />
        ) : null}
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
        {withheld ? (
          <p className="src-viewer__note" aria-live="polite">
            {WITHHELD_NOTE}
          </p>
        ) : (
          <article className="src-paper">
            <div className="src-paper__head">
              <span>
                {active.filename} · p.{shownPage}
              </span>
              <span className="src-paper__tools">
                <CopyQuoteButton text={active.snippet} />
                <span className="match-pill">
                  {matches} {matches === 1 ? "match" : "matches"}
                </span>
              </span>
            </div>
            <h3 className="src-paper__title">{active.title || active.filename}</h3>
            {evidence ? (
              <p className="kb-note">
                Verified receipt · {evidence.kind}
                {evidence.docVersion ? ` · ${evidence.docVersion}` : ""}
                {evidence.effectiveFrom
                  ? ` · effective ${evidence.effectiveFrom.slice(0, 10)}`
                  : ""}
              </p>
            ) : null}
            {doc ? (
              <DocumentPages doc={doc} citation={active} page={page} onPage={setPage} />
            ) : (
              <>
                <blockquote className="src-paper__quote" data-cite={active.index}>
                  <span className="src-paper__qnum" aria-hidden="true">
                    {active.index}
                  </span>
                  {active.snippet}
                </blockquote>
                {docState?.kind === "loading" ? (
                  <p className="src-paper__status">Loading the full document…</p>
                ) : null}
                {docState?.kind === "failed" ? (
                  <p className="src-paper__status">
                    The full document isn't available; showing the cited passage.
                  </p>
                ) : null}
              </>
            )}
          </article>
        )}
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
