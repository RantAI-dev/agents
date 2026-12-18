// The one seam between a generated image and the asset service. "Add to project" goes through
// the asset service's confirmed promotion once the image is a library asset. There is no route
// that places a generated image into an artifact, so "Use in artifact" stays unavailable with a
// reason a screen reader can reach.

import type { ImageGenerationDto } from "@rantai/api-client";
import type { AssetProject } from "../assets/AssetPicker";

export interface AssetAction {
  id: "use" | "project";
  label: string;
  available: boolean;
  /** Why it is unavailable; read out with the disabled control. */
  reason: string;
}

export interface ImageAssetContext {
  /** The project the chat belongs to, if any. */
  project: AssetProject | null;
  /** Whether the asset library knows the image: `null` while that is being checked. */
  inLibrary: boolean | null;
}

const NO_PLACEMENT = "Artifacts can’t take a generated image directly yet. Ask in chat to use it.";

function projectReason(job: ImageGenerationDto, ctx: ImageAssetContext): string | null {
  if (!job.assetId) return "The image isn’t saved yet.";
  if (!ctx.project) return "Move this chat into a project to share the image there.";
  if (!ctx.project.canEdit) return "You need edit access to add images to this project.";
  if (ctx.inLibrary === null) return "Checking the image…";
  if (!ctx.inLibrary)
    return "This image isn’t in the asset library yet, so it can’t join a project.";
  return null;
}

export function imageAssetActions(
  job: ImageGenerationDto,
  ctx: ImageAssetContext = { project: null, inLibrary: null },
): readonly AssetAction[] {
  const project = projectReason(job, ctx);
  return [
    { id: "use", label: "Use in artifact", available: false, reason: NO_PLACEMENT },
    { id: "project", label: "Add to project", available: project === null, reason: project ?? "" },
  ];
}

/** What the card asks the chat when the person wants another proposal instead of a job call. */
export const IMAGE_ASKS = {
  regenerate: "Generate another version of this image.",
  retry: "Try generating that image again.",
  useExisting: "Use an existing image instead of generating one.",
  skip: "Continue without the image.",
} as const;
