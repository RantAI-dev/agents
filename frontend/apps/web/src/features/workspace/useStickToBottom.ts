import { type RefObject, useCallback, useEffect, useRef, useState } from "react";

/** Within this many pixels of the end still counts as "at the bottom". */
export const NEAR_BOTTOM_PX = 96;

export function isNearBottom(el: {
  scrollTop: number;
  scrollHeight: number;
  clientHeight: number;
}): boolean {
  return el.scrollHeight - el.scrollTop - el.clientHeight <= NEAR_BOTTOM_PX;
}

/** The element that actually scrolls: the closest ancestor with scrollable overflow. */
export function scrollParent(el: HTMLElement | null): HTMLElement | null {
  for (let node = el?.parentElement ?? null; node; node = node.parentElement) {
    const { overflowY } = getComputedStyle(node);
    if (overflowY === "auto" || overflowY === "scroll") return node;
  }
  return null;
}

/**
 * Keeps the conversation pinned to its end while new content arrives, unless the reader has
 * scrolled up; `away` drives the "Scroll to bottom" button.
 */
export function useStickToBottom(anchor: RefObject<HTMLElement | null>, contentKey: unknown) {
  const [away, setAway] = useState(false);
  const pinned = useRef(true);
  const scroller = useRef<HTMLElement | null>(null);

  useEffect(() => {
    const el = scrollParent(anchor.current);
    scroller.current = el;
    if (!el) return;
    let previous = el.scrollTop;
    const onScroll = () => {
      // A widening storyboard can move the browser's scroll anchor down before resize fires.
      pinned.current = isNearBottom(el) || (pinned.current && el.scrollTop >= previous);
      previous = el.scrollTop;
      setAway(!pinned.current);
    };
    el.addEventListener("scroll", onScroll, { passive: true });
    // Storyboards and edit previews can grow after the message text has stopped changing.
    const content = anchor.current?.parentElement;
    const observer =
      typeof ResizeObserver === "undefined"
        ? null
        : new ResizeObserver(() => {
            if (pinned.current) el.scrollTop = el.scrollHeight;
          });
    if (content) observer?.observe(content);
    return () => {
      observer?.disconnect();
      el.removeEventListener("scroll", onScroll);
    };
  }, [anchor]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: `contentKey` is the trigger.
  useEffect(() => {
    const el = scroller.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  }, [contentKey]);

  const jump = useCallback(() => {
    const el = scroller.current;
    if (!el) return;
    pinned.current = true;
    setAway(false);
    el.scrollTo({ top: el.scrollHeight, behavior: "smooth" });
  }, []);

  return { away, jump };
}
