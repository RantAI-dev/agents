// Leaving the saved-version comparison returns to Preview and focuses the film, not the page.

import { type RefObject, useEffect, useState } from "react";

/** The film surface inside the preview host, if it is present and focusable. */
export function previewFilmTarget(
  host: Pick<HTMLElement, "querySelector"> | null,
): HTMLElement | null {
  return host?.querySelector<HTMLElement>(".mp, .mc") ?? null;
}

export function useSavedCompareLeave(
  host: RefObject<HTMLElement | null>,
  tab: string,
  setTab: (tab: "preview") => void,
  showPreview: () => void,
): () => void {
  const [pending, setPending] = useState(false);
  useEffect(() => {
    if (!pending || tab !== "preview") return;
    setPending(false);
    previewFilmTarget(host.current)?.focus({ preventScroll: true });
  }, [pending, tab, host]);
  return () => {
    showPreview();
    setTab("preview");
    setPending(true);
  };
}
