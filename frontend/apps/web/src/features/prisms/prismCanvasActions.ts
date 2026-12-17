// Canvas title and duplicate actions, kept out of PrismCanvas so the surface stays compact.

import type { RantaiApi } from "@rantai/api-client";

export async function renamePrism(
  api: RantaiApi,
  prismId: string,
  previousTitle: string,
  nextTitle: string,
  setDisplayTitle: (title: string) => void,
  setNotice: (message: string | null) => void,
): Promise<void> {
  setDisplayTitle(nextTitle);
  try {
    const saved = await api.updatePrism(prismId, { title: nextTitle });
    setDisplayTitle(saved.title);
    setNotice(`Renamed to "${saved.title}".`);
  } catch {
    setDisplayTitle(previousTitle);
    setNotice("Couldn't rename this Prism.");
  }
}

export function duplicatePrism(
  api: RantaiApi,
  prismId: string,
  displayTitle: string,
  version: number,
  setNotice: (message: string | null) => void,
  onExpand: (() => void) | undefined,
): void {
  void api
    .duplicatePrism(prismId, { title: `${displayTitle} (Copy)`, version })
    .then((copy) => {
      setNotice(`Duplicated as "${copy.title}".`);
      onExpand?.();
    })
    .catch(() => setNotice("Couldn't duplicate this Prism."));
}
