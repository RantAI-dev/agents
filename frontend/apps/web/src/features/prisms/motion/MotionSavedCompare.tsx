// A visual comparison of two saved cuts, linked only through persisted PrismVersionDto lineage.
// The selected version chooses the transition from the saved version before it.

import type { PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { type ReactNode, useMemo } from "react";
import { MotionCompare } from "./MotionCompare";
import { savedCompareAt } from "./compare";
import { motionMedia } from "./media";
import type { CompareView } from "./reviseStore";

/** What the version-identity contract supplies for one saved cut; absent on base until integrated. */
export interface SavedCompareIdentity {
  ok: boolean;
  /** The verified saved build key (checkSavedVersion(...).buildKey). */
  buildKey?: string | null;
  /** Rendered VersionIdentityNotice when the saved build is unavailable or mismatched. */
  notice?: ReactNode;
}

export function MotionSavedCompare({
  api,
  prismId,
  title,
  versions,
  selectedVersion,
  onLeave,
  identityOf,
}: {
  api?: RantaiApi | undefined;
  prismId: string;
  title: string;
  versions: readonly PrismVersionDto[];
  selectedVersion: number;
  /** Leaves the Diff comparison for Preview without discarding any work. */
  onLeave?: (() => void) | undefined;
  /** Version-identity contract seam (N09); pass checkSavedVersion + VersionIdentityNotice. */
  identityOf?: ((version: number) => SavedCompareIdentity) | undefined;
}) {
  const saved = useMemo(
    () => savedCompareAt(versions, selectedVersion),
    [versions, selectedVersion],
  );
  if (!saved) {
    const hasPrevious = versions.some((v) => v.version < selectedVersion);
    return (
      <div className="pc-diff pc-diff--empty">
        <p className="pc-empty">
          {hasPrevious
            ? `v${selectedVersion} has no validated lineage from the previous version, so the cuts can't be linked.`
            : `v${selectedVersion} is the first version, so there is nothing to compare.`}
        </p>
      </div>
    );
  }
  const beforeIdentity = identityOf?.(saved.baseVersion);
  const afterIdentity = identityOf?.(saved.nextVersion);
  for (const identity of [beforeIdentity, afterIdentity]) {
    if (identity && !identity.ok) return <>{identity.notice ?? null}</>;
  }
  const compare: CompareView = {
    proposalId: `saved:${saved.baseVersion}:${saved.nextVersion}`,
    slotEpoch: 0,
    baseVersion: saved.baseVersion,
    nextVersion: saved.nextVersion,
    candidateDigest: "",
    ...(beforeIdentity?.buildKey ? { beforeBuildKey: beforeIdentity.buildKey } : {}),
    ...(afterIdentity?.buildKey ? { afterBuildKey: afterIdentity.buildKey } : {}),
    lineage: null,
    lineageMaps: saved.maps,
    before: saved.before,
    after: { ok: true, scene: saved.after },
    frames: [],
    layers: [],
  };
  return (
    <MotionCompare
      compare={compare}
      title={title}
      prismId={prismId}
      version={saved.baseVersion}
      beforeMedia={api ? motionMedia(api, prismId, saved.baseVersion) : undefined}
      afterMedia={api ? motionMedia(api, prismId, saved.nextVersion) : undefined}
      onLeave={onLeave}
    />
  );
}
