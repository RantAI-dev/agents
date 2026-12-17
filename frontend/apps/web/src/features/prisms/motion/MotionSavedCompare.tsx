// A visual comparison of two saved cuts, linked only through persisted PrismVersionDto lineage.
// The selected version chooses the transition from the saved version before it.

import type { PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { useMemo } from "react";
import { MotionCompare } from "./MotionCompare";
import { savedCompareAt } from "./compare";
import { motionMedia } from "./media";
import type { CompareView } from "./reviseStore";

export function MotionSavedCompare({
  api,
  prismId,
  title,
  versions,
  selectedVersion,
}: {
  api?: RantaiApi | undefined;
  prismId: string;
  title: string;
  versions: readonly PrismVersionDto[];
  selectedVersion: number;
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
  const compare: CompareView = {
    proposalId: `saved:${saved.baseVersion}:${saved.nextVersion}`,
    baseVersion: saved.baseVersion,
    nextVersion: saved.nextVersion,
    candidateDigest: "",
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
    />
  );
}
