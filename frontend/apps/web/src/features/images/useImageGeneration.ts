import type { ImageGenerationDto, ImageModelDto, ImageProposalDto } from "@rantai/api-client";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { RantaiApi } from "../../lib/api";
import type { ImageAssetApi } from "./ImageAssetActions";
import { type JobApi, watchImageJob } from "./jobWatch";
import {
  type ProposalApi,
  type ProposalController,
  createProposalController,
} from "./proposalController";

export type ImageCardApi = ProposalApi &
  JobApi &
  Pick<RantaiApi, "cancelImageGeneration" | "listImageModels" | "imageGenerationOutputUrl"> &
  ImageAssetApi;

/** One controller per mounted card; an unmount drops its pending re-quote. */
export function useProposalController(
  api: ProposalApi,
  chatId: string,
  proposal: ImageProposalDto,
  models: readonly ImageModelDto[],
): ProposalController {
  const modelsRef = useRef(models);
  modelsRef.current = models;
  const [controller] = useState(() =>
    createProposalController({ api, chatId, proposal, models: () => modelsRef.current }),
  );
  useEffect(() => () => controller.dispose(), [controller]);
  useSyncExternalStore(controller.subscribe, controller.get, controller.get);
  return controller;
}

/** Re-renders once when `at` passes, so an expired quote disables Generate without a click. */
export function useNowAfter(at: string): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const ms = Date.parse(at) - Date.now();
    if (!Number.isFinite(ms) || ms <= 0) return;
    const t = setTimeout(() => setNow(Date.now()), Math.min(ms + 50, 2_147_000_000));
    return () => clearTimeout(t);
  }, [at]);
  return now;
}

export interface JobView {
  job: ImageGenerationDto | null;
  error: string | null;
  cancelling: boolean;
  cancel: () => void;
  retry: () => void;
}

/** Reads the job until it ends; unmounting stops the reads. */
export function useImageJob(
  api: ImageCardApi,
  jobId: string,
  initial: ImageGenerationDto | null,
): JobView {
  const [job, setJob] = useState<ImageGenerationDto | null>(initial);
  const [error, setError] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const initialRef = useRef(initial);
  useEffect(() => {
    setError(null);
    const stop = watchImageJob({
      api,
      jobId,
      initial: attempt === 0 ? initialRef.current : null,
      onJob: setJob,
      onError: setError,
    });
    return stop;
  }, [api, jobId, attempt]);
  const cancel = () => {
    if (cancelling) return;
    setCancelling(true);
    api
      .cancelImageGeneration(jobId)
      .then(setJob)
      .catch(() => setError("Couldn’t cancel. Check again."))
      .finally(() => setCancelling(false));
  };
  return { job, error, cancelling, cancel, retry: () => setAttempt((n) => n + 1) };
}
