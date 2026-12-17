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
/** Operational analytics report one painted live frame in ten so a long play is not a flood. */
export const LIVE_SAMPLE_EVERY = 10;
/** Live frames above this are slow; a frame at exactly 33.3 ms passes. */
export const SLOW_FRAME_MS = 33.3;
/** Live-playback p95 budget. */
export const LIVE_BUDGET_MS = 25;
/** Visible pin budget after a confirmed pause. */
export const PIN_VISIBLE_BUDGET_MS = 100;
/** Anything longer is a stalled tab, not a timing. */
const MAX_VALUE_MS = 600_000;
/** Bounded recent window for operational page-lifetime statistics. */
export const OPERATIONAL_HISTORY_LIMIT = 512;

export type TelemetrySampling = "operational" | "complete";

/** Exact statistics from every live frame of a controlled run, never sampled or rounded. */
export interface MotionTrialSummary {
  frames: number;
  dropped: number;
  failed: number;
  slowFrames: number;
  slowFraction: number;
  overBudgetFrames: number;
  p50Ms: number | null;
  p95Ms: number | null;
  maxMs: number | null;
  pinVisible: {
    count: number;
    overBudget: number;
    p50Ms: number | null;
    p95Ms: number | null;
    maxMs: number | null;
  };
}

export interface MotionTrial {
  /** One live frame from worker receipt through paint. */
  frame: (valueMs: number) => void;
  dropped: () => void;
  failed: () => void;
  /** From the confirmed pause to the draft pin's first visible frame. */
  pinVisible: (valueMs: number) => void;
  summary: () => MotionTrialSummary;
  reset: () => void;
}

const percentile = (sorted: readonly number[], fraction: number): number | null => {
  if (sorted.length === 0) return null;
  const rank = Math.min(sorted.length, Math.max(1, Math.ceil(sorted.length * fraction)));
  return sorted[rank - 1] ?? null;
};

const emptyTrialSummary = (): MotionTrialSummary => ({
  frames: 0,
  dropped: 0,
  failed: 0,
  slowFrames: 0,
  slowFraction: 0,
  overBudgetFrames: 0,
  p50Ms: null,
  p95Ms: null,
  maxMs: null,
  pinVisible: { count: 0, overBudget: 0, p50Ms: null, p95Ms: null, maxMs: null },
});

/** Controlled-run collector, separate from sampled analytics; optional bounded ring. */
export function createMotionTrial(limit = Number.POSITIVE_INFINITY): MotionTrial {
  let frames: number[] = [];
  let pins: number[] = [];
  let dropped = 0;
  let failed = 0;
  const valid = (valueMs: number) => Number.isFinite(valueMs) && valueMs >= 0;
  const push = (list: number[], value: number) => {
    list.push(value);
    if (list.length > limit) list.shift();
  };
  return {
    frame(valueMs) {
      if (valid(valueMs)) push(frames, valueMs);
    },
    dropped() {
      dropped += 1;
    },
    failed() {
      failed += 1;
    },
    pinVisible(valueMs) {
      if (valid(valueMs)) push(pins, valueMs);
    },
    summary() {
      const sortedFrames = [...frames].sort((a, b) => a - b);
      const sortedPins = [...pins].sort((a, b) => a - b);
      const slowFrames = frames.filter((ms) => ms > SLOW_FRAME_MS).length;
      return {
        frames: frames.length,
        dropped,
        failed,
        slowFrames,
        slowFraction: frames.length === 0 ? 0 : slowFrames / frames.length,
        overBudgetFrames: frames.filter((ms) => ms > LIVE_BUDGET_MS).length,
        p50Ms: percentile(sortedFrames, 0.5),
        p95Ms: percentile(sortedFrames, 0.95),
        maxMs: sortedFrames.at(-1) ?? null,
        pinVisible: {
          count: pins.length,
          overBudget: pins.filter((ms) => ms > PIN_VISIBLE_BUDGET_MS).length,
          p50Ms: percentile(sortedPins, 0.5),
          p95Ms: percentile(sortedPins, 0.95),
          maxMs: sortedPins.at(-1) ?? null,
        },
      };
    },
    reset() {
      frames = [];
      pins = [];
      dropped = 0;
      failed = 0;
    },
  };
}

export interface TelemetryEnv {
  fetch: (url: string, init: RequestInit) => Promise<unknown>;
  /** `navigator.sendBeacon`, when the page has it. */
  sendBeacon: ((url: string, data: Blob) => boolean) | null;
  device: () => MotionDevice;
  schedule: (run: () => void, ms: number) => () => void;
}

export interface TelemetryOptions {
  /**
   * `operational` samples one painted live frame in ten and keeps only a bounded local window;
   * `complete` is an explicit controlled run that queues every painted frame and keeps every one.
   */
  sampling?: TelemetrySampling;
}

export interface MotionTelemetry {
  record: (metric: MotionMetric, valueMs: number) => void;
  /** One live playback frame from worker receipt through paint; unrounded. */
  liveFrame: (valueMs: number) => void;
  /** A queued live frame replaced before it painted. */
  droppedFrame: () => void;
  /** A live frame whose paint failed. */
  failedFrame: () => void;
  /** From the confirmed pause to the draft pin's first visible frame. */
  pinVisible: (valueMs: number) => void;
  /** Current controlled-run summary, or the bounded operational window when none is started. */
  trial: () => MotionTrialSummary;
  /** Starts a fresh complete controlled run recording every frame and pin without a cap. */
  startTrial: () => void;
  /** Clears the active controlled run and the bounded operational history. */
  resetTrial: () => void;
  /** Sends what is queued now, with `fetch`. */
  flush: () => void;
  /** The page is going away: `sendBeacon` survives unload; `fetch` with `keepalive` if it refuses. */
  flushOnHide: () => void;
  /** Queued operational samples, for tests. */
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

export function createMotionTelemetry(
  env: TelemetryEnv,
  options: TelemetryOptions = {},
): MotionTelemetry {
  let queue: MotionSample[] = [];
  let cancel: (() => void) | null = null;
  let frames = 0;
  const sampling = options.sampling ?? "operational";
  const operational = createMotionTrial(OPERATIONAL_HISTORY_LIMIT);
  let activeTrial: MotionTrial | null = sampling === "complete" ? createMotionTrial() : null;
  const trial = (): MotionTrial => activeTrial ?? operational;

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
    // Keep the exact value: threshold counters compare before any presentation rounding.
    const value = Math.min(valueMs, MAX_VALUE_MS);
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
      operational.frame(valueMs);
      activeTrial?.frame(valueMs);
      frames += 1;
      if (sampling === "complete" || frames % LIVE_SAMPLE_EVERY === 0) {
        record("live_frame", valueMs);
      }
    },
    droppedFrame: () => {
      operational.dropped();
      activeTrial?.dropped();
    },
    failedFrame: () => {
      operational.failed();
      activeTrial?.failed();
    },
    pinVisible: (valueMs) => {
      operational.pinVisible(valueMs);
      activeTrial?.pinVisible(valueMs);
      record("pin_visible", valueMs);
    },
    trial: () => trial().summary(),
    startTrial: () => {
      activeTrial = createMotionTrial();
    },
    resetTrial: () => {
      operational.reset();
      activeTrial?.reset();
      frames = 0;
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
  droppedFrame: () => undefined,
  failedFrame: () => undefined,
  pinVisible: () => undefined,
  trial: emptyTrialSummary,
  startTrial: () => undefined,
  resetTrial: () => undefined,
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
