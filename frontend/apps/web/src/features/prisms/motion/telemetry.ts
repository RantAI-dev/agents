// Pilot timings for the §9 scorecard. Fire-and-forget: samples are batched, sent without waiting,
// and dropped on any failure. A sample is a metric name, a duration and a device class; nothing
// else (no ids, titles or text) can enter the payload.

export const METRICS = [
  "first_preview",
  "warm_seek",
  "live_frame",
  "pin_visible",
  "comment_ack",
  "compare_toggle",
] as const;
export type MotionMetric = (typeof METRICS)[number];
export type MotionDevice = "desktop" | "phone";

export interface MotionSample {
  metric: MotionMetric;
  valueMs: number;
  device: MotionDevice;
}

export const TELEMETRY_PATH = "/v1/telemetry/motion";
/** The server takes at most 50 samples per call. */
export const MAX_BATCH = 50;
export const FLUSH_MS = 10_000;
/** Live playback reports one frame in ten, so a long play doesn't flood the batch. */
export const LIVE_SAMPLE_EVERY = 10;
/** Anything longer is a stalled tab, not a timing. */
const MAX_VALUE_MS = 600_000;

export interface TelemetryEnv {
  fetch: (url: string, init: RequestInit) => Promise<unknown>;
  /** `navigator.sendBeacon`, when the page has it. */
  sendBeacon: ((url: string, data: Blob) => boolean) | null;
  device: () => MotionDevice;
  schedule: (run: () => void, ms: number) => () => void;
}

export interface MotionTelemetry {
  record: (metric: MotionMetric, valueMs: number) => void;
  /** One live playback frame's paint time; only every tenth is kept. */
  liveFrame: (valueMs: number) => void;
  /** Sends what is queued now, with `fetch`. */
  flush: () => void;
  /** The page is going away: `sendBeacon` survives unload; `fetch` with `keepalive` if it refuses. */
  flushOnHide: () => void;
  /** Queued samples, for tests. */
  queued: () => readonly MotionSample[];
}

const KNOWN = new Set<string>(METRICS);

/** Phones are a coarse pointer on a narrow screen; anything else reviews as desktop. */
export function deviceClass(coarse: boolean, width: number): MotionDevice {
  return coarse && width <= 728 ? "phone" : "desktop";
}

function payload(samples: readonly MotionSample[]): string {
  // Rebuilt field by field, so nothing but these three values can ride along.
  return JSON.stringify({
    samples: samples.map((s) => ({ metric: s.metric, valueMs: s.valueMs, device: s.device })),
  });
}

export function createMotionTelemetry(env: TelemetryEnv): MotionTelemetry {
  let queue: MotionSample[] = [];
  let cancel: (() => void) | null = null;
  let frames = 0;

  const take = (): MotionSample[][] => {
    cancel?.();
    cancel = null;
    const batches: MotionSample[][] = [];
    for (let i = 0; i < queue.length; i += MAX_BATCH) batches.push(queue.slice(i, i + MAX_BATCH));
    queue = [];
    return batches;
  };

  const post = (body: string, keepalive: boolean) => {
    try {
      void env
        .fetch(TELEMETRY_PATH, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body,
          credentials: "same-origin",
          keepalive,
        })
        .catch(() => undefined);
    } catch {
      // Telemetry never affects the page.
    }
  };

  const flush = () => {
    for (const batch of take()) post(payload(batch), false);
  };

  const record = (metric: MotionMetric, valueMs: number) => {
    if (!KNOWN.has(metric) || !Number.isFinite(valueMs) || valueMs < 0) return;
    let device: MotionDevice = "desktop";
    try {
      device = env.device();
    } catch {
      // Keep the default class.
    }
    const value = Math.round(Math.min(valueMs, MAX_VALUE_MS) * 10) / 10;
    queue.push({ metric, valueMs: value, device });
    if (queue.length >= MAX_BATCH) flush();
    else if (!cancel) {
      cancel = env.schedule(() => {
        cancel = null;
        flush();
      }, FLUSH_MS);
    }
  };

  return {
    record,
    liveFrame: (valueMs) => {
      frames += 1;
      if (frames % LIVE_SAMPLE_EVERY === 0) record("live_frame", valueMs);
    },
    flush,
    flushOnHide: () => {
      for (const batch of take()) {
        const body = payload(batch);
        let sent = false;
        try {
          const blob = new Blob([body], { type: "application/json" });
          sent = env.sendBeacon?.(TELEMETRY_PATH, blob) === true;
        } catch {
          sent = false;
        }
        if (!sent) post(body, true);
      }
    },
    queued: () => queue,
  };
}

const idle: MotionTelemetry = {
  record: () => undefined,
  liveFrame: () => undefined,
  flush: () => undefined,
  flushOnHide: () => undefined,
  queued: () => [],
};

let page: MotionTelemetry | null = null;

/**
 * The page's recorder. The API is same-origin with Origin-checked cookie CSRF and no token
 * header, so a beacon (which sends Origin and cookies) is accepted like any other POST.
 */
export function motionTelemetry(): MotionTelemetry {
  if (page) return page;
  if (typeof window === "undefined" || typeof document === "undefined") return idle;
  const coarse =
    typeof window.matchMedia === "function" ? window.matchMedia("(pointer: coarse)") : null;
  page = createMotionTelemetry({
    fetch: (url, init) => globalThis.fetch(url, init),
    sendBeacon:
      typeof navigator !== "undefined" && typeof navigator.sendBeacon === "function"
        ? (url, data) => navigator.sendBeacon(url, data)
        : null,
    device: () => deviceClass(coarse?.matches ?? false, window.innerWidth),
    schedule: (run, ms) => {
      const t = setTimeout(run, ms);
      return () => clearTimeout(t);
    },
  });
  const recorder = page;
  window.addEventListener("pagehide", () => recorder.flushOnHide());
  return page;
}

/** A monotonic clock in milliseconds; `performance.now()` where it exists. */
export function nowMs(): number {
  return typeof performance !== "undefined" ? performance.now() : Date.now();
}
