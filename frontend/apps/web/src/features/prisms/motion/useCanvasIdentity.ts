import type { PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { useMotionEngine } from "./engine";
import type { IdentityRefreshControl } from "./identityRefresh";
import { motionMedia } from "./media";
import { loadedPlayerIdentity } from "./versionIdentity";
import {
  type VersionIdentityAdapter,
  createVersionIdentityAdapter,
} from "./versionIdentityAdapter";

/** The version-identity adapter for one canvas: saved cuts, notices and proof fingerprints. */
export function useCanvasIdentity(
  api: RantaiApi,
  prismId: string,
  versions: readonly PrismVersionDto[],
  version: number,
  motion: boolean,
  refresh: IdentityRefreshControl | undefined,
): VersionIdentityAdapter {
  const engine = useMotionEngine();
  return createVersionIdentityAdapter({
    versions,
    loaded: loadedPlayerIdentity(engine),
    mediaFor: motion ? (v) => motionMedia(api, prismId, v) : undefined,
    refreshFor: (v) => (v === version ? refresh : undefined),
  });
}
