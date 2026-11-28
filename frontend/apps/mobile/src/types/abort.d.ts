// Hermes / React Native ship WHATWG AbortController, but `lib: ES2022` + bun-types leave these
// interfaces empty without `lib.dom`; declare only the members the mobile app uses.

interface AbortSignal {
  readonly aborted: boolean;
  addEventListener(type: "abort", listener: () => void, options?: { once?: boolean }): void;
  removeEventListener(type: "abort", listener: () => void): void;
}

interface AbortController {
  readonly signal: AbortSignal;
  abort(reason?: unknown): void;
}
