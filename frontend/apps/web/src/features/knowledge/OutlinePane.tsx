import type {
  RemoteContentResponse,
  RemoteSectionDto,
  RemoteStructureResponse,
} from "@rantai/api-client";
import { Button, cx } from "@rantai/ui";
import "../../styles/kbInspector.css";
import { Pending } from "./Pending";
import { type Load, READ_MAX_CHARS, minLevelOf, pageRange, sectionDepth } from "./inspector";

/** Structural markers (`bab`, `pasal`, `ayat`) are worth a badge; a generic one is not. */
const GENERIC_MARKERS = new Set(["heading", "section", "paragraph", "page"]);

/** The outline: marker badge (`bab`, `pasal`), title and page range per section. */
export function OutlineTree({
  sections,
  activeId,
  onSelect,
}: {
  sections: readonly RemoteSectionDto[];
  activeId: string | null;
  onSelect: (sec: RemoteSectionDto) => void;
}) {
  const min = minLevelOf(sections);
  return (
    <ol className="kbi-outline" aria-label="Document outline">
      {sections.map((sec) => {
        const pages = pageRange(sec);
        return (
          <li key={sec.id} style={{ paddingLeft: `${sectionDepth(sec, min) * 14}px` }}>
            <button
              type="button"
              className={cx("kbi-sec", sec.id === activeId && "is-active")}
              aria-current={sec.id === activeId ? "true" : undefined}
              onClick={() => onSelect(sec)}
            >
              {sec.marker && !GENERIC_MARKERS.has(sec.marker) ? (
                <span className="kbi-sec__marker rai-mono">{sec.marker}</span>
              ) : null}
              <span className="kbi-sec__title">{sec.title || "Untitled section"}</span>
              {pages ? <span className="kbi-sec__pages rai-mono">{pages}</span> : null}
            </button>
          </li>
        );
      })}
    </ol>
  );
}

/** The exact text the agent would read for the selected section (or the whole document). */
export function Reader({
  content,
  heading,
  loadingMore = false,
  onLoadMore,
  page = null,
  onOpenPage,
}: {
  content: Load<RemoteContentResponse>;
  heading: string;
  loadingMore?: boolean;
  onLoadMore?: () => void;
  /** The page the section starts on. */
  page?: number | null;
  onOpenPage?: ((page: number) => void) | undefined;
}) {
  if (content.kind !== "ready") return <Pending state={content} what="text" />;
  const text = content.data.text?.trim() ?? "";
  return (
    <article className="kbi-reader" aria-label="Section text">
      <header className="kbi-reader__bar">
        <h3 className="kbi-reader__head">{heading}</h3>
        {page !== null && onOpenPage ? (
          <Button size="sm" variant="ghost" onClick={() => onOpenPage(page)}>
            Open page {page}
          </Button>
        ) : null}
      </header>
      {text ? <pre className="kbi-reader__text">{text}</pre> : <p className="kb-note">No text.</p>}
      {content.data.truncated ? (
        <div className="kbi-reader__more">
          <p className="kb-note">
            Showing {text.length.toLocaleString()} characters
            {content.data.nextCursor ? "." : ` (first ${READ_MAX_CHARS.toLocaleString()}).`}
          </p>
          {content.data.nextCursor && onLoadMore ? (
            <Button size="sm" variant="secondary" disabled={loadingMore} onClick={onLoadMore}>
              {loadingMore ? "Loading…" : "Load more text"}
            </Button>
          ) : null}
        </div>
      ) : null}
    </article>
  );
}

export function OutlinePane({
  structure,
  content,
  activeId,
  onSelect,
  loadingMore = false,
  onLoadMore,
  onOpenPage,
}: {
  structure: Load<RemoteStructureResponse>;
  content: Load<RemoteContentResponse>;
  activeId: string | null;
  onSelect: (sec: RemoteSectionDto) => void;
  loadingMore?: boolean;
  onLoadMore?: () => void;
  /** Shows the section's page in the original file; left out when the file has no pages. */
  onOpenPage?: ((page: number) => void) | undefined;
}) {
  if (structure.kind !== "ready") return <Pending state={structure} what="outline" />;
  const sections = structure.data.sections ?? [];
  const active = sections.find((s) => s.id === activeId);
  return (
    <div className={cx("kbi-split", sections.length === 0 && "kbi-split--single")}>
      {sections.length > 0 ? (
        <nav className="kbi-split__nav">
          <p className="kbi-split__count">
            {sections.length} {sections.length === 1 ? "section" : "sections"}
          </p>
          <OutlineTree sections={sections} activeId={activeId} onSelect={onSelect} />
        </nav>
      ) : null}
      <div className="kbi-split__main">
        {sections.length === 0 ? (
          <p className="kb-note">No outline for this document; showing its full text.</p>
        ) : null}
        <Reader
          content={content}
          heading={active?.title ?? "Full document"}
          loadingMore={loadingMore}
          page={active?.pageStart ?? null}
          {...(onLoadMore ? { onLoadMore } : {})}
          {...(onOpenPage ? { onOpenPage } : {})}
        />
      </div>
    </div>
  );
}
