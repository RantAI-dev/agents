import type { AssetDto, ImageGenerationDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useEffect, useId, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { AssetApprovalDialog, useApprovalFlow } from "../assets/AssetApprovalDialog";
import type { AssetProject } from "../assets/AssetPicker";
import { imageAssetActions } from "./assetActions";

export type ImageAssetApi = Pick<RantaiApi, "getAsset" | "promoteAssetToProject">;

/** Whether the asset library serves this id; only asked when the answer can enable something. */
function useInLibrary(api: ImageAssetApi, assetId: string | null, ask: boolean): boolean | null {
  const [known, setKnown] = useState<{ id: string; ok: boolean } | null>(null);
  useEffect(() => {
    if (!ask || !assetId) return;
    let live = true;
    api.getAsset(assetId).then(
      (asset) => live && setKnown({ id: assetId, ok: asset.status === "ready" }),
      () => live && setKnown({ id: assetId, ok: false }),
    );
    return () => {
      live = false;
    };
  }, [api, assetId, ask]);
  return known && known.id === assetId ? known.ok : null;
}

/** "Use in artifact" and "Add to project" under a finished image. */
export function ImageAssetActions({
  api,
  job,
  project,
  label,
}: {
  api: ImageAssetApi;
  job: ImageGenerationDto;
  project: AssetProject | null;
  label: string;
}) {
  const reasonBase = useId();
  const assetId = job.assetId ?? null;
  const inLibrary = useInLibrary(api, assetId, Boolean(project?.canEdit));
  const actions = imageAssetActions(job, { project, inLibrary });
  const [flow, state] = useApprovalFlow<AssetDto>({
    send: (confirmToken, key) =>
      api.promoteAssetToProject(project?.id ?? "", { assetId: assetId ?? "", confirmToken }, key),
    copy: {
      forbidden: "You can’t add this image to the project. Ask someone who can edit it.",
      gone: "This image or project is no longer available.",
    },
  });
  const added = state.phase === "done";
  const off = actions.filter((a) => !a.available);
  return (
    <>
      {actions.map((a) => {
        const enabled = a.available && !added && state.phase === "idle";
        return (
          <Button
            key={a.id}
            size="sm"
            variant="ghost"
            aria-disabled={!enabled}
            aria-describedby={a.available ? undefined : `${reasonBase}-${a.id}`}
            className={enabled ? undefined : "img-actions__off"}
            onClick={(e) => {
              if (!enabled) {
                e.preventDefault();
                return;
              }
              if (a.id === "project") flow.start();
            }}
          >
            {a.id === "project" && added ? "Added to project" : a.label}
          </Button>
        );
      })}
      {off.map((a) => (
        <p key={a.id} id={`${reasonBase}-${a.id}`} className="img-note img-actions__reason">
          {a.reason}
        </p>
      ))}
      {added ? (
        <output className="img-note img-actions__reason" aria-live="polite">
          Added to “{project?.name}”. Project members can now use it.
        </output>
      ) : null}
      {project ? (
        <AssetApprovalDialog
          kind="promote"
          flow={flow}
          state={state}
          label={label}
          projectName={project.name}
        />
      ) : null}
    </>
  );
}
