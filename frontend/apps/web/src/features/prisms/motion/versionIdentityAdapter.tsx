// Build-owned adapter for consumers on the proof/compare branch: it turns persisted version
// identities into verified build keys, notices and saved proof engine fingerprints without
// duplicating the identity checks in each component.

import type { PrismVersionDto } from "@rantai/api-client";
import type { ReactNode } from "react";
import { VersionIdentityNotice } from "./VersionIdentityNotice";
import type { IdentityRefreshControl } from "./identityRefresh";
import type { MotionMedia } from "./useMotionStage";
import {
  type IdentityCheck,
  type LoadedPlayerIdentity,
  checkSavedVersion,
  savedEngineFingerprintFor,
} from "./versionIdentity";

/** Shape accepted by MotionSavedCompare.identityOf on the proof/compare branch. */
export interface SavedCompareIdentityView {
  ok: boolean;
  buildKey?: string | null;
  notice?: ReactNode;
}

export interface VersionIdentityAdapter {
  /** Full identity check for one saved cut, including the actual version and source digest. */
  checkVersion: (version: PrismVersionDto) => IdentityCheck;
  /** Verified saved engine fingerprint for MotionProofFallback / MotionPlayer / InviteReviewLayout. */
  savedEngineFingerprint: (version: PrismVersionDto) => string | null;
  /** Lookup by version number for MotionSavedCompare.identityOf. */
  identityOf: (version: number) => SavedCompareIdentityView;
  savedEngineFingerprintOf: (version: number) => string | null;
}

export function createVersionIdentityAdapter({
  versions,
  loaded,
  mediaFor,
  refreshFor,
}: {
  versions: readonly PrismVersionDto[];
  loaded: LoadedPlayerIdentity | null;
  mediaFor?: ((version: number) => MotionMedia | undefined) | undefined;
  refreshFor?: ((version: number) => IdentityRefreshControl | undefined) | undefined;
}): VersionIdentityAdapter {
  const find = (version: number) => versions.find((item) => item.version === version);
  const checkVersion = (version: PrismVersionDto): IdentityCheck =>
    checkSavedVersion(version, loaded);
  const savedEngineFingerprint = (version: PrismVersionDto): string | null =>
    savedEngineFingerprintFor(version);
  const identityOf = (version: number): SavedCompareIdentityView => {
    const record = find(version);
    if (!record) {
      return {
        ok: false,
        notice: (
          <VersionIdentityNotice
            check={{
              ok: false,
              reason: "missing",
              identity: null,
              savedEngine: null,
              loadedEngine: loaded?.engineFingerprint ?? null,
              hasProof: false,
            }}
            identity={null}
          />
        ),
      };
    }
    const check = checkVersion(record);
    if (check.ok) return { ok: true, buildKey: check.buildKey };
    return {
      ok: false,
      notice: (
        <VersionIdentityNotice
          check={check}
          identity={record.motionIdentity ?? null}
          media={mediaFor?.(version)}
          refresh={refreshFor?.(version)}
        />
      ),
    };
  };
  return {
    checkVersion,
    savedEngineFingerprint,
    identityOf,
    savedEngineFingerprintOf: (version) => {
      const record = find(version);
      return record ? savedEngineFingerprint(record) : null;
    },
  };
}
