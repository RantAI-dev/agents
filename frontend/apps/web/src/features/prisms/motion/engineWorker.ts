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
  now: () => performance.timeOrigin + performance.now(),
  decodeImage: (png) => createImageBitmap(new Blob([png], { type: "image/png" })),
  fastPathSupported: canvasFiltersWork,
});

scope.onmessage = (e) => void host.handle(e.data);
