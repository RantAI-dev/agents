import type { PrismDetailDto, PrismVersionDto } from "@rantai/api-client";

/** Ascending versions, so the stepper and Diff can find neighbours. */
export function sortedVersions(detail: PrismDetailDto): PrismVersionDto[] {
  return [...detail.versions].sort((a, b) => a.version - b.version);
}

export function previousVersion(
  versions: readonly PrismVersionDto[],
  version: number,
): PrismVersionDto | null {
  let best: PrismVersionDto | null = null;
  for (const v of versions)
    if (v.version < version && (!best || v.version > best.version)) best = v;
  return best;
}
