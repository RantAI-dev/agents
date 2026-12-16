// One E04 worker: renders its share of the Sola frames and hashes each draw list and raster.

import { SOLA_RASTER, loadSola, sha256 } from "./sola";
import { diskEngine } from "./testing";

declare const self: {
  onmessage: ((e: { data: number[] }) => void) | null;
  postMessage(v: unknown): void;
};

self.onmessage = (e) => {
  const film = loadSola(diskEngine().fonts);
  const out = e.data.map((frame) => ({
    frame,
    drawList: film.drawListHash(frame),
    raster: sha256(film.render(frame, SOLA_RASTER.width, SOLA_RASTER.height)),
  }));
  film.free();
  self.postMessage(out);
};
