// The module worker that hosts the WebAssembly engine for one player (or for posters). It is created
// from the app's own origin and receives no credentials: the parent fetches fonts and stills with
// the user's session and transfers the bytes (spec §4).

import { initEngine } from "@rantai/motion-engine";
import { createEngineHost } from "./engineHost";
import { canvasFiltersWork } from "./fastPath";

// The app compiles with the DOM library, where `self` is a Window; here it is the worker scope.
const scope = self as unknown as {
  postMessage(message: unknown, transfer: Transferable[]): void;
  onmessage: ((e: MessageEvent) => void) | null;
};

const host = createEngineHost({
  post: (message, transfer = []) => scope.postMessage(message, transfer),
  initEngine: (module) => initEngine(module),
  now: () => performance.now(),
  // Until the server's normalized stills ship (spec §7.5), other formats are normalized here.
  normalizeStill: async (still) => {
    const bitmap = await createImageBitmap(new Blob([still.bytes], { type: still.mime }));
    const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    canvas.getContext("2d")?.drawImage(bitmap, 0, 0);
    bitmap.close();
    const blob = await canvas.convertToBlob({ type: "image/png" });
    return new Uint8Array(await blob.arrayBuffer());
  },
  decodeImage: (png) => createImageBitmap(new Blob([png], { type: "image/png" })),
  fastPathSupported: canvasFiltersWork,
});

scope.onmessage = (e) => void host.handle(e.data);
