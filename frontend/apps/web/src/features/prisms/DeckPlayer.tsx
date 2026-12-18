import type { RantaiApi } from "@rantai/api-client";
import { Badge, Button, Icon, cx } from "@rantai/ui";
import { type KeyboardEvent, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import "./deckPlayer.css";
import { VisualSlot, visualOf, visualRefsOf } from "./DeckVisual";
import { downloadText, printWithClass } from "./canvasFiles";
import { CanvasGlyph } from "./canvasGlyphs";
import {
  type DeckCheck,
  type DeckDocument,
  parseDeck,
  validatePrismDeck,
  violationText,
} from "./prismModel";
import { BuildFailedError, deckKeyStep, downloadName, loadExportableHtml } from "./prismRuntime";
export { type DeckVisualView, visualOf } from "./DeckVisual";

type DeckSlide = DeckDocument["slides"][number];

/** "42% — Activation" → { value: "42%", label: "Activation" }. */
export function splitMetric(bullet: string): { value: string; label: string } {
  const sep = /\s+[—–|-]\s+|:\s+/.exec(bullet);
  if (sep) {
    return {
      value: bullet.slice(0, sep.index).trim(),
      label: bullet.slice(sep.index + sep[0].length).trim(),
    };
  }
  const lead = /^\s*([^\s]*\d[^\s]*)\s+(.+)$/.exec(bullet);
  if (lead) return { value: lead[1] ?? "", label: lead[2] ?? "" };
  return { value: bullet.trim(), label: "" };
}

/** Value and label cards, plus the lines without a label, which read as notes under them. */
export function splitMetrics(bullets: readonly string[]) {
  const metrics: { bullet: string; value: string; label: string }[] = [];
  const notes: string[] = [];
  for (const bullet of bullets) {
    const m = splitMetric(bullet);
    if (m.value && m.label) metrics.push({ bullet, ...m });
    else notes.push(bullet.trim());
  }
  return { metrics, notes };
}

/** Two columns split on an explicit `---` / `||` bullet, otherwise down the middle. */
export function splitColumns(bullets: readonly string[]): [string[], string[]] {
  const marker = bullets.findIndex((b) => /^\s*(-{3,}|\|\|)\s*$/.test(b));
  if (marker >= 0) return [bullets.slice(0, marker), bullets.slice(marker + 1)];
  const half = Math.ceil(bullets.length / 2);
  return [bullets.slice(0, half), bullets.slice(half)];
}

export function SlideView({
  slide,
  deckTitle,
  index,
  total,
  media,
  mediaLoading = false,
}: {
  slide: DeckSlide;
  deckTitle: string;
  index: number;
  total: number;
  /** Authorized per-version media URLs keyed by visual ref (omitted offline/SSR). */
  media?: Readonly<Record<string, string>> | undefined;
  mediaLoading?: boolean | undefined;
}) {
  const { bullets } = slide;
  const visual = visualOf(slide);
  let content: ReactNode;
  switch (slide.layoutKind) {
    case "title":
      content = (
        <div className="dk-title">
          <span className="dk-eyebrow">{deckTitle}</span>
          <h2 className="dk-h1">{slide.heading}</h2>
          {bullets[0] ? <p className="dk-sub">{bullets[0]}</p> : null}
          {bullets.length > 1 ? <p className="dk-meta">{bullets.slice(1).join(" · ")}</p> : null}
        </div>
      );
      break;
    case "two_column": {
      const [left, right] = splitColumns(bullets);
      content = (
        <>
          <h2 className="dk-h2">{slide.heading}</h2>
          <div className="dk-cols">
            {[left, right].map((col, c) => (
              <ul key={c === 0 ? "left" : "right"} className="dk-bullets dk-col">
                {col.map((b) => (
                  <li key={b}>{b}</li>
                ))}
              </ul>
            ))}
          </div>
        </>
      );
      break;
    }
    case "metric": {
      const { metrics, notes } = splitMetrics(bullets);
      content = (
        <>
          <h2 className="dk-h2">{slide.heading}</h2>
          <div className="dk-metrics">
            {metrics.map((m) => (
              <div key={m.bullet} className="dk-metric">
                <span className="dk-metric__value">{m.value}</span>
                <span className="dk-metric__label">{m.label}</span>
              </div>
            ))}
          </div>
          {notes.map((note) => (
            <p key={note} className="dk-metric-note">
              {note}
            </p>
          ))}
        </>
      );
      break;
    }
    case "diagram":
      content = (
        <>
          <h2 className="dk-h2">{slide.heading}</h2>
          <ol className="dk-flow">
            {bullets.map((b, i) => (
              <li key={b} className="dk-flow__node">
                <span className="dk-flow__step">{i + 1}</span>
                <span>{b}</span>
              </li>
            ))}
          </ol>
        </>
      );
      break;
    default:
      content = (
        <>
          <h2 className="dk-h2">{slide.heading}</h2>
          <ul className="dk-bullets">
            {bullets.map((b) => (
              <li key={b}>{b}</li>
            ))}
          </ul>
        </>
      );
  }
  const visualSrc = visual ? media?.[visual.ref] : undefined;
  const background = visual?.position === "background";
  const split = visual && !background;
  return (
    <div
      className={cx(
        "dk-slide",
        `dk-slide--${slide.layoutKind}`,
        visual && "dk-slide--visual",
        visual && `dk-slide--visual-${visual.position}`,
        visual && `dk-slide--fit-${visual.fit}`,
      )}
      data-layout={slide.layoutKind}
    >
      {visual && background ? (
        <VisualSlot
          key={visualSrc ?? "no-src"}
          visual={visual}
          src={visualSrc}
          loading={mediaLoading}
        />
      ) : null}
      {split ? (
        <div className="dk-slide__body dk-slide__body--split">
          <div className="dk-slide__content">{content}</div>
          <VisualSlot
            key={visualSrc ?? "no-src"}
            visual={visual}
            src={visualSrc}
            loading={mediaLoading}
          />
        </div>
      ) : (
        <div className="dk-slide__body">{content}</div>
      )}
      <span className="dk-slide__num rai-mono">
        {index + 1} / {total}
      </span>
    </div>
  );
}

export interface DeckPlayerProps {
  body: string;
  title: string;
  api?: RantaiApi | undefined;
  prismId?: string;
  version?: number;
  initialIndex?: number;
  initialNotes?: boolean;
  initialAudit?: DeckCheck;
  /** Authorized media URLs keyed by visual ref; supplied directly in tests/stories. */
  media?: Readonly<Record<string, string>> | undefined;
}

function auditBadge(check: DeckCheck) {
  if (check.kind === "invalid-json")
    return (
      <Badge tone="danger" dot>
        Invalid deck
      </Badge>
    );
  const { result } = check;
  if (!result.valid)
    return (
      <Badge tone="danger" dot>
        Schema failed
      </Badge>
    );
  if (result.layoutStatus === "passed")
    return (
      <Badge tone="success" dot>
        Layout passed
      </Badge>
    );
  if (result.layoutStatus === "failed")
    return (
      <Badge tone="danger" dot>
        Layout failed
      </Badge>
    );
  return (
    <Badge tone="neutral" dot>
      Layout not run
    </Badge>
  );
}

/** Downloads the standalone HTML of a built deck, or returns a user-facing notice when refused. */
export function exportDeckHtml(
  api: RantaiApi,
  prismId: string,
  version: number,
  title: string,
  download: (name: string, content: string, mime: string) => void = downloadText,
): Promise<string | null> {
  return loadExportableHtml(api, prismId, version).then(
    (html) => {
      download(downloadName(title, version, "html"), html, "text/html");
      return null;
    },
    (err: unknown) =>
      err instanceof BuildFailedError
        ? `v${version} doesn't build, so there is no page to download. Fix it first.`
        : "Couldn't build the standalone HTML.",
  );
}

/** A 16:9 player: thumbnails, keyboard paging, speaker notes, fullscreen, print and audit. */
export function DeckPlayer({
  body,
  title,
  api,
  prismId,
  version,
  initialIndex = 0,
  initialNotes = false,
  initialAudit,
  media,
}: DeckPlayerProps) {
  const deck = parseDeck(body);
  const count = deck?.slides.length ?? 0;
  const [index, setIndex] = useState(Math.min(initialIndex, Math.max(0, count - 1)));
  const [notes, setNotes] = useState(initialNotes);
  const [audit, setAudit] = useState<DeckCheck | "running" | null>(initialAudit ?? null);
  const [exportError, setExportError] = useState<string | null>(null);
  const [full, setFull] = useState(false);
  const [loadedMedia, setLoadedMedia] = useState<Readonly<Record<string, string>>>(media ?? {});
  const [mediaLoading, setMediaLoading] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const thumbs = useRef<HTMLOListElement>(null);
  const visualRefs = useMemo(() => visualRefsOf(body), [body]);

  useEffect(() => {
    if (media) setLoadedMedia(media);
  }, [media]);

  useEffect(() => {
    if (media || !api || !prismId || version === undefined || visualRefs.length === 0) return;
    let active = true;
    setMediaLoading(true);
    api.listPrismVersionAssets(prismId, version).then(
      (page) => {
        if (!active) return;
        const next: Record<string, string> = {};
        for (const pin of page.data) {
          if (pin.allowedUse !== "place" || !pin.isAvailable) continue;
          if (!visualRefs.includes(pin.handle)) continue;
          next[pin.handle] = api.assetThumbnailUrl(
            `/v1/prisms/${encodeURIComponent(prismId)}/versions/${version}/assets/content?handle=${encodeURIComponent(pin.handle)}`,
          );
        }
        setLoadedMedia(next);
        setMediaLoading(false);
      },
      () => {
        if (!active) return;
        setLoadedMedia({});
        setMediaLoading(false);
      },
    );
    return () => {
      active = false;
    };
  }, [api, prismId, version, visualRefs, media]);
  const activeMedia = media ?? loadedMedia;

  useEffect(() => {
    const onChange = () => setFull(document.fullscreenElement === root.current);
    document.addEventListener("fullscreenchange", onChange);
    return () => document.removeEventListener("fullscreenchange", onChange);
  }, []);
  useEffect(() => {
    thumbs.current
      ?.querySelector<HTMLElement>(`[data-index="${index}"]`)
      ?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
  }, [index]);
  if (!deck || count === 0) {
    return <p className="pc-empty">This deck isn't valid JSON yet. Fix it in Source.</p>;
  }
  const at = Math.min(index, count - 1);
  const slide = deck.slides[at] as DeckSlide;

  const onKey = (e: KeyboardEvent) => {
    const next = deckKeyStep(e.key, at, count);
    if (next === null) return;
    e.preventDefault();
    setIndex(next);
  };
  const runAudit = () => {
    if (!api) return;
    setAudit("running");
    void validatePrismDeck(api, body, true).then(setAudit, () => setAudit(null));
  };
  const exportHtml = () => {
    if (!api || !prismId || version === undefined) return;
    setExportError(null);
    void exportDeckHtml(api, prismId, version, title).then((err) => {
      if (err) setExportError(err);
    });
  };

  return (
    <div
      ref={root}
      className={cx("dk", full && "dk--full")}
      // biome-ignore lint/a11y/noNoninteractiveTabindex: the player is the keyboard target for paging
      tabIndex={0}
      onKeyDown={onKey}
      aria-roledescription="slide deck"
      aria-label={`${deck.title} · slide ${at + 1} of ${count}`}
    >
      <div className="dk-bar">
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Previous slide"
          disabled={at === 0}
          icon={<Icon name="chevron-left" size={15} />}
          onClick={() => setIndex((i) => Math.max(0, i - 1))}
        />
        <span className="dk-count rai-mono" aria-live="polite">
          {at + 1} / {count}
        </span>
        <Button
          size="sm"
          variant="ghost"
          iconOnly
          aria-label="Next slide"
          disabled={at >= count - 1}
          icon={<Icon name="chevron-right" size={15} />}
          onClick={() => setIndex((i) => Math.min(count - 1, i + 1))}
        />
        <span className="pc-grow" />
        <Button
          size="sm"
          variant={notes ? "secondary" : "ghost"}
          aria-pressed={notes}
          icon={<CanvasGlyph name="notes" size={13} />}
          onClick={() => setNotes((v) => !v)}
        >
          Notes
        </Button>
        <Button
          size="sm"
          variant="ghost"
          icon={<CanvasGlyph name="expand" size={13} />}
          onClick={() =>
            full ? void document.exitFullscreen?.() : void root.current?.requestFullscreen?.()
          }
        >
          {full ? "Exit" : "Fullscreen"}
        </Button>
        <Button
          size="sm"
          variant="ghost"
          icon={<CanvasGlyph name="printer" size={13} />}
          onClick={() => printWithClass("dk-printing")}
        >
          Print
        </Button>
        {api && prismId ? (
          <>
            <Button
              size="sm"
              variant="ghost"
              icon={<CanvasGlyph name="download" size={13} />}
              onClick={exportHtml}
            >
              HTML
            </Button>
            <Button
              size="sm"
              disabled={audit === "running"}
              icon={<Icon name="gauge" size={13} />}
              onClick={runAudit}
            >
              {audit === "running" ? "Auditing…" : "Audit layout"}
            </Button>
          </>
        ) : null}
      </div>

      {exportError ? (
        <output className="dk-audit" role="alert">
          <Badge tone="danger" dot>
            Export failed
          </Badge>
          <span className="pc-muted">{exportError}</span>
          <button
            type="button"
            className="dk-audit__close"
            aria-label="Dismiss export notice"
            onClick={() => setExportError(null)}
          >
            <Icon name="x" size={13} />
          </button>
        </output>
      ) : null}

      {audit && audit !== "running" ? (
        <AuditResult check={audit} onClose={() => setAudit(null)} />
      ) : null}

      <div className="dk-stage">
        <SlideView
          slide={slide}
          deckTitle={deck.title}
          index={at}
          total={count}
          media={activeMedia}
          mediaLoading={mediaLoading}
        />
      </div>
      {notes ? (
        <aside className="dk-notes" aria-label="Speaker notes">
          <span className="dk-notes__label">Speaker notes</span>
          <p>{slide.speakerNotes?.trim() || "No notes for this slide."}</p>
        </aside>
      ) : null}
      <ol ref={thumbs} className="dk-thumbs" aria-label="Slides">
        {deck.slides.map((s, i) => (
          <li key={`${s.slideNumber}-${s.heading}`} data-index={i}>
            <button
              type="button"
              className={cx("dk-thumb", i === at && "is-active")}
              aria-label={`Slide ${i + 1}: ${s.heading}`}
              aria-current={i === at ? "true" : undefined}
              onClick={() => setIndex(i)}
            >
              <SlideView
                slide={s}
                deckTitle={deck.title}
                index={i}
                total={count}
                media={activeMedia}
                mediaLoading={mediaLoading}
              />
            </button>
          </li>
        ))}
      </ol>
      <div className="dk-print" aria-hidden="true">
        {deck.slides.map((s, i) => (
          <SlideView
            key={`${s.slideNumber}-${s.heading}`}
            slide={s}
            deckTitle={deck.title}
            index={i}
            total={count}
            media={activeMedia}
            mediaLoading={mediaLoading}
          />
        ))}
      </div>
    </div>
  );
}

function AuditResult({ check, onClose }: { check: DeckCheck; onClose: () => void }) {
  const lines =
    check.kind === "invalid-json"
      ? ["The source isn't a valid deck JSON document."]
      : [
          ...(check.result.deckError ?? []).map((e) => `${e.field}: ${e.message}`),
          ...check.result.layoutViolations.map(violationText),
        ];
  return (
    <output className="dk-audit" aria-label="Layout audit">
      {auditBadge(check)}
      {lines.length > 0 ? (
        <ul className="dk-audit__list">
          {lines.map((l) => (
            <li key={l}>{l}</li>
          ))}
        </ul>
      ) : check.kind === "checked" && check.result.layoutStatus === "not_run" ? (
        <span className="pc-muted">The browser audit didn't run, so layout is unverified.</span>
      ) : (
        <span className="pc-muted">No overflow, clipping or console errors.</span>
      )}
      <button
        type="button"
        className="dk-audit__close"
        aria-label="Dismiss audit"
        onClick={onClose}
      >
        <Icon name="x" size={13} />
      </button>
    </output>
  );
}
