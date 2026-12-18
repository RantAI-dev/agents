import { Icon, cx } from "@rantai/ui";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { type DeckDocument, parseDeck } from "./prismModel";

type DeckSlide = DeckDocument["slides"][number];

export type DeckVisualView = {
  ref: string;
  alt: string;
  fit: "contain" | "cover";
  position: "left" | "right" | "background";
};

/** Safely reads the optional slide visual; malformed or missing fields use documented defaults. */
export function visualOf(slide: DeckSlide): DeckVisualView | null {
  const raw = slide.visual as unknown;
  if (!raw || typeof raw !== "object") return null;
  const value = raw as Record<string, unknown>;
  const ref = typeof value.ref === "string" ? value.ref.trim() : "";
  if (!ref) return null;
  const position =
    value.position === "left" || value.position === "background" ? value.position : "right";
  return {
    ref,
    alt: typeof value.alt === "string" ? value.alt : "",
    fit: value.fit === "cover" ? "cover" : "contain",
    position,
  };
}

export function visualRefsOf(body: string): string[] {
  const deck = parseDeck(body);
  if (!deck) return [];
  const refs: string[] = [];
  for (const slide of deck.slides) {
    const visual = visualOf(slide);
    if (visual && !refs.includes(visual.ref)) refs.push(visual.ref);
  }
  return refs;
}

export function VisualSlot({
  visual,
  src,
  loading,
}: {
  visual: DeckVisualView;
  src: string | undefined;
  loading: boolean;
}) {
  const [state, setState] = useState<"loading" | "ready" | "error">("loading");
  const imgRef = useRef<HTMLImageElement>(null);
  useEffect(() => {
    const img = imgRef.current;
    if (img?.complete) setState(img.naturalWidth > 0 ? "ready" : "error");
  }, []);
  const fallbackLabel = visual.alt.trim()
    ? `Image unavailable: ${visual.alt.trim()}`
    : "Image unavailable";
  const className = cx(
    "dk-visual",
    `dk-visual--${visual.position}`,
    `dk-visual--fit-${visual.fit}`,
  );
  let body: ReactNode;
  if (src && state !== "error") {
    body = (
      <>
        <img
          ref={imgRef}
          className={cx("dk-visual__img", `dk-visual__img--${visual.fit}`)}
          src={src}
          alt={visual.alt}
          onLoad={() => setState("ready")}
          onError={() => setState("error")}
        />
        {state === "loading" ? (
          <output className="dk-visual__loading" aria-live="polite">
            Loading image…
          </output>
        ) : null}
      </>
    );
  } else if (!src && loading) {
    body = (
      <output className="dk-visual__loading" aria-live="polite">
        Loading image…
      </output>
    );
  } else {
    body = (
      <span className="dk-visual__fallback" role="img" aria-label={fallbackLabel}>
        <Icon name="image" size={20} />
        <span>Image unavailable</span>
      </span>
    );
  }
  return (
    <figure className={className} aria-busy={src ? state === "loading" : loading}>
      {body}
    </figure>
  );
}
