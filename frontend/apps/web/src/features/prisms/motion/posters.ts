// Card posters: frame 0 from the engine, rendered by one shared worker for every card on the page
// so a gallery never starts a worker per thumbnail. Recent posters are kept for remounts.

import { MAX_READ_SCHEMA, engineAssets } from "./engine";
import { type EngineClient, type WorkerLike, createEngineClient } from "./engineClient";
import type { MotionScene } from "./scene";
import { fetchStills, renderSize } from "./useMotionStage";

let client: EngineClient | null = null;
const cache = new Map<string, Promise<ImageData>>();
const KEEP = 32;

function shared(): EngineClient {
  if (!client) {
    const worker = new Worker(new URL("./engineWorker.ts", import.meta.url), {
      type: "module",
      name: "motion-posters",
    });
    const next = createEngineClient(worker as unknown as WorkerLike);
    next.init(engineAssets(), null);
    client = next;
  }
  return client;
}

/** Frame 0 at `maxWidth` device pixels or less; rejects with the engine's code. */
export function renderPoster(
  scene: MotionScene,
  sceneJson: string,
  maxWidth: number,
  fileUrl: ((fileId: string) => string) | undefined,
): Promise<ImageData> {
  const { width, height } = renderSize(scene.width, scene.height, Math.min(maxWidth, scene.width));
  const key = `${width}:${sceneJson}`;
  const known = cache.get(key);
  if (known) return known;
  const job = fetchStills(scene, fileUrl)
    .then((stills) =>
      shared().still({ sceneJson, maxSchema: MAX_READ_SCHEMA, frame: 0, width, height, stills }),
    )
    .then((s) => new ImageData(new Uint8ClampedArray(s.rgba), s.width, s.height));
  job.catch(() => cache.delete(key));
  cache.set(key, job);
  if (cache.size > KEEP) cache.delete(cache.keys().next().value as string);
  return job;
}
