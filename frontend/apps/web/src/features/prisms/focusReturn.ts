// Focus goes back where it came from when a drawer, popover or comparison closes. It is only
// moved when closing dropped it (onto the page body or an element that is gone), so a click that
// already put focus somewhere else is never overridden.

import { useEffect, useRef } from "react";

export interface FocusTarget {
  focus: (options?: FocusOptions) => void;
  readonly isConnected: boolean;
}

/** Where focus should go after a close, or null to leave it alone. */
export function focusAfterClose(
  opener: FocusTarget | null,
  active: FocusTarget | null,
  body: unknown,
  fallback: (() => FocusTarget | null) | undefined,
): FocusTarget | null {
  const lost = active === null || active === body || !active.isConnected;
  if (!lost) return null;
  // Opened while nothing had focus (the body): there is no opener to go back to.
  if (opener && opener !== body && opener.isConnected) return opener;
  const next = fallback?.() ?? null;
  return next?.isConnected ? next : null;
}

const activeElement = (): FocusTarget | null =>
  typeof document === "undefined" ? null : (document.activeElement as HTMLElement | null);

/**
 * While `open`, remembers what had focus when it opened; when it closes, returns focus there (or
 * to `fallback()` when the opener is gone).
 */
export function useFocusReturn(open: boolean, fallback?: () => FocusTarget | null): void {
  const opener = useRef<FocusTarget | null>(null);
  const back = useRef(fallback);
  back.current = fallback;
  useEffect(() => {
    if (!open) return;
    opener.current = activeElement();
    return () => {
      const from = opener.current;
      opener.current = null;
      // After this commit removes the closed surface, focus may have fallen to the body.
      queueMicrotask(() => {
        const to = focusAfterClose(from, activeElement(), document.body, back.current);
        to?.focus({ preventScroll: true });
      });
    };
  }, [open]);
}
