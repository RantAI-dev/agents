import type { ImageGenerationDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useState } from "react";
import type { AssetProject } from "../assets/AssetPicker";
import { ImageAssetActions } from "./ImageAssetActions";
import { IMAGE_ASKS } from "./assetActions";
import { chargeCopy, isJobRunning, jobStatusCopy } from "./jobWatch";
import { type ImageCardApi, type JobView, useImageJob } from "./useImageGeneration";

interface Props {
  api: ImageCardApi;
  jobId: string;
  /** The approval response; absent after a reload, when the first read fetches the job. */
  initial?: ImageGenerationDto | null;
  prompt?: string | undefined;
  /** Sends a normal chat message; `undefined` while the chat is busy. */
  ask?: ((text: string) => void) | undefined;
  /** The chat's project, for "Add to project". */
  project?: AssetProject | null | undefined;
}

function thumbnailSrc(api: ImageCardApi, url: string): string {
  return /^https?:\/\//.test(url) ? url : api.imageGenerationOutputUrl(url);
}

export function ImageJobStatus({ api, jobId, initial = null, prompt, ask, project }: Props) {
  const view = useImageJob(api, jobId, initial);
  return <JobBody view={view} api={api} prompt={prompt} ask={ask} project={project} />;
}

export function JobBody({
  view,
  api,
  prompt,
  ask,
  project = null,
}: {
  view: JobView;
  api: ImageCardApi;
  prompt?: string | undefined;
  ask?: ((text: string) => void) | undefined;
  project?: AssetProject | null | undefined;
}) {
  const { job, error } = view;
  const [broken, setBroken] = useState(false);
  const running = job ? isJobRunning(job) : !error;
  const status = error ?? (job ? jobStatusCopy(job) : "Checking on your image…");
  return (
    <div className="img-job" data-state={job?.status ?? (error ? "lost" : "loading")}>
      <output className="img-job__status" aria-live="polite">
        {running && !error ? (
          <span className="msg__pulse" aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
        ) : null}
        {status}
      </output>
      {error ? (
        <div className="img-actions">
          <Button size="sm" variant="ghost" onClick={view.retry}>
            Check again
          </Button>
        </div>
      ) : job && running ? (
        <div className="img-actions">
          <Button size="sm" variant="ghost" disabled={view.cancelling} onClick={view.cancel}>
            {view.cancelling ? "Cancelling…" : "Cancel"}
          </Button>
        </div>
      ) : job?.status === "succeeded" ? (
        <>
          {job.assetThumbnailUrl && !broken ? (
            <img
              className="img-job__thumb"
              src={thumbnailSrc(api, job.assetThumbnailUrl)}
              alt={prompt ? `Generated image: ${prompt}` : "Generated image"}
              loading="lazy"
              onError={() => setBroken(true)}
            />
          ) : (
            <p className="img-note">The preview couldn’t load. The image is saved.</p>
          )}
          <div className="img-actions">
            <Button
              size="sm"
              variant="secondary"
              disabled={!ask}
              onClick={() => ask?.(IMAGE_ASKS.regenerate)}
            >
              Regenerate
            </Button>
            <ImageAssetActions
              api={api}
              job={job}
              project={project}
              label={prompt ? `Generated image: ${prompt.slice(0, 60)}` : "Generated image"}
            />
          </div>
        </>
      ) : job ? (
        <>
          <p className="img-note">{chargeCopy(job)}</p>
          <div className="img-actions">
            <Button
              size="sm"
              variant="secondary"
              disabled={!ask}
              onClick={() => ask?.(IMAGE_ASKS.retry)}
            >
              Retry
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={!ask}
              onClick={() => ask?.(IMAGE_ASKS.useExisting)}
            >
              Use existing
            </Button>
          </div>
        </>
      ) : null}
    </div>
  );
}
