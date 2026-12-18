// The one seam between a generated image and the asset service. Until that service ships, its
// actions show as unavailable with a reason a screen reader can reach.

import type { ImageGenerationDto } from "@rantai/api-client";

export interface AssetAction {
  label: string;
  available: boolean;
  /** Why it is unavailable; read out with the disabled control. */
  reason: string;
}

const NOT_YET = "Needs the asset library, which isn't available in this workspace yet.";

export function imageAssetActions(_job: ImageGenerationDto): readonly AssetAction[] {
  return [
    { label: "Use in artifact", available: false, reason: NOT_YET },
    { label: "Add to project", available: false, reason: NOT_YET },
  ];
}

/** What the card asks the chat when the person wants another proposal instead of a job call. */
export const IMAGE_ASKS = {
  regenerate: "Generate another version of this image.",
  retry: "Try generating that image again.",
  useExisting: "Use an existing image instead of generating one.",
  skip: "Continue without the image.",
} as const;
