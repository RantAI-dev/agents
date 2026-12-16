import type { PrismDto, PrismKind, RantaiApi } from "@rantai/api-client";
import { type ReactNode, type RefObject, useEffect, useRef, useState } from "react";
import { pageSnippet } from "../knowledge/kbFiles";
import { SlideView } from "./DeckPlayer";
import { motionPoster } from "./motion/MotionPreview";
import { motionMedia } from "./motion/media";
import type { MotionMedia } from "./motion/useMotionStage";
import "./prismThumb.css";
import { asPrismKind, parseDeck, shownVersion } from "./prismModel";
import {
  isFrameKind,
  loadRenderedHtml,
  peekRenderedHtml,
  svgDataUrl,
  themedSvg,
} from "./prismRuntime";
import { PrismCardCover } from "./prismTemplates";

/** What a card draws: the compiled page, or the source of a Prism that needs no build. */
export type ThumbContent = { kind: PrismKind; source: string };

/** The page is laid out as on a desktop and then shrunk; a diagram has no such layout. */
const PAGE_WIDTH = 1280;
const DIAGRAM_WIDTH = 560;
const CODE_LINES = 14;

// ---- Loading ----

/** Every app is compiled on the server, so a gallery asks for a few at a time. */
const MAX_LOADS = 3;
let loads = 0;
const waiting: (() => void)[] = [];

/** Runs `work` when there is room, or not at all once its card has left the screen. */
export async function whenRoom<T>(
  wanted: () => boolean,
  work: () => Promise<T>,
): Promise<T | null> {
  if (loads >= MAX_LOADS) await new Promise<void>((go) => waiting.push(go));
  else loads += 1;
  // A waiting load takes over the place of the one that ended, so the count stays as it is.
  try {
    return wanted() ? await work() : null;
  } finally {
    const next = waiting.shift();
    if (next) next();
    else loads -= 1;
  }
}

/** Versions never change, so a source is read once; kept per client, which is per sign-in. */
const sources = new WeakMap<RantaiApi, Map<string, string>>();

async function loadSource(api: RantaiApi, prism: PrismDto): Promise<string> {
  const known = sources.get(api) ?? new Map<string, string>();
  sources.set(api, known);
  const version = shownVersion(prism) ?? 0;
  const key = `${prism.id}:${version}`;
  const hit = known.get(key);
  if (hit !== undefined) return hit;
  const { versions } = await api.getPrism(prism.id);
  const found = versions.find((v) => v.version === version);
  const source = found?.bodyContent ?? "";
  const body = asPrismKind(prism.kind) === "svg" ? themedSvg(source, found?.resolvedTheme) : source;
  known.set(key, body);
  return body;
}

/** Follows whether the element is on or near the screen. */
function useNear(ref: RefObject<Element | null>): boolean {
  const [near, setNear] = useState(false);
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof IntersectionObserver === "undefined") return;
    const io = new IntersectionObserver(
      (entries) => setNear(entries.at(-1)?.isIntersecting ?? false),
      {
        rootMargin: "200px",
      },
    );
    io.observe(el);
    return () => io.disconnect();
  }, [ref]);
  return near;
}

// ---- Drawing ----

/** A running page at card size. Cards cannot be typed into or clicked: `inert` covers the frame. */
function PageThumb({ html, width }: { html: string; width: number }) {
  const box = useRef<HTMLDivElement>(null);
  const [scale, setScale] = useState(0);
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const fit = () => setScale(el.clientWidth / width);
    fit();
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(fit);
    ro.observe(el);
    return () => ro.disconnect();
  }, [width]);
  return (
    <div ref={box} className="pt-page">
      {scale > 0 ? (
        <iframe
          title="Preview"
          tabIndex={-1}
          sandbox="allow-scripts"
          referrerPolicy="no-referrer"
          srcDoc={html}
          style={{ width, height: `${100 / scale}%`, transform: `scale(${scale})` }}
        />
      ) : null}
    </div>
  );
}

/** The content of a Prism at card size, or null when there is nothing to draw. */
export function thumbOf({ kind, source }: ThumbContent, media?: MotionMedia): ReactNode {
  if (!source.trim()) return null;
  if (kind === "motion") return motionPoster(source, media);
  if (isFrameKind(kind)) {
    return <PageThumb html={source} width={kind === "mermaid" ? DIAGRAM_WIDTH : PAGE_WIDTH} />;
  }
  if (kind === "svg") return <img className="pt-image" src={svgDataUrl(source)} alt="" />;
  if (kind === "deck") {
    const deck = parseDeck(source);
    const first = deck?.slides[0];
    if (!deck || !first) return null;
    return (
      <div className="pt-slide">
        <SlideView slide={first} deckTitle={deck.title} index={0} total={deck.slides.length} />
      </div>
    );
  }
  if (kind === "code") {
    return <pre className="pt-code">{source.split("\n").slice(0, CODE_LINES).join("\n")}</pre>;
  }
  const { heading, body } = pageSnippet(source);
  return (
    <div className="pt-text">
      {heading ? <strong>{heading}</strong> : null}
      <span>{body}</span>
    </div>
  );
}

/**
 * What a Prism looks like, on its card. The cover for its kind stands in while it loads and when it
 * cannot be drawn. Away from the screen a running page is taken down, so a long gallery stays light.
 */
export function PrismThumb({ api, prism }: { api?: RantaiApi | undefined; prism: PrismDto }) {
  const ref = useRef<HTMLDivElement>(null);
  const near = useNear(ref);
  const kind = asPrismKind(prism.kind);
  const { id } = prism;
  // Nothing published yet: the card shows its kind, not a draft that may not work.
  const version = shownVersion(prism) ?? 0;
  const [loaded, setLoaded] = useState<{ version: number; source: string } | null>(() => {
    const source = isFrameKind(kind) ? peekRenderedHtml(id, version) : null;
    return source === null ? null : { version, source };
  });
  const source = loaded?.version === version ? loaded.source : null;

  // biome-ignore lint/correctness/useExhaustiveDependencies: the id and version name the content.
  useEffect(() => {
    if (!api || !near || source !== null || version < 1) return;
    let alive = true;
    whenRoom(
      () => alive,
      () => (isFrameKind(kind) ? loadRenderedHtml(api, id, version) : loadSource(api, prism)),
    ).then(
      (next) => {
        if (alive && next !== null) setLoaded({ version, source: next });
      },
      () => undefined, // The cover stays; opening the Prism shows what is wrong.
    );
    return () => {
      alive = false;
    };
  }, [api, near, source, kind, id, version]);

  return (
    <div ref={ref} className="pt" aria-hidden="true" inert>
      {(near &&
        source !== null &&
        thumbOf({ kind, source }, api && motionMedia(api, id, version))) || (
        <PrismCardCover kind={kind} />
      )}
    </div>
  );
}
