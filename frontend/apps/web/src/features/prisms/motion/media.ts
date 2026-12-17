// A saved version's server-made media: the native engine's poster and normalized stills (§7.5).

import type { RantaiApi } from "@rantai/api-client";
import type { MotionMedia } from "./useMotionStage";

export function motionMedia(api: RantaiApi, prismId: string, version: number): MotionMedia {
  return {
    posterUrl: api.motionPosterUrl(prismId, version),
    still: (assetId) => api.motionStill(prismId, version, assetId),
    frameProof: (frame, signal) => api.motionFrameProof(prismId, version, frame, signal),
  };
}
