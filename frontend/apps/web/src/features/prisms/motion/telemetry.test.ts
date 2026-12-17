import { describe, expect, test } from "bun:test";
import {
  FLUSH_MS,
  MAX_BATCH,
  type MotionMetric,
  OPERATIONAL_HISTORY_LIMIT,
  PIN_VISIBLE_BUDGET_MS,
  SLOW_FRAME_MS,
  TELEMETRY_PATH,
  type TelemetryEnv,
  type TelemetryOptions,
  createMotionTelemetry,
  createMotionTrial,
  deviceClass,
} from "./telemetry";

interface Sent {
  url: string;
  init: RequestInit;
  samples: { metric: string; valueMs: number; device: string }[];
}

function harness(over: Partial<TelemetryEnv> = {}, options: TelemetryOptions = {}) {
  const sent: Sent[] = [];
  const timers: { run: () => void; ms: number; live: boolean }[] = [];
  const env: TelemetryEnv = {
    fetch: async (url, init) => {
      sent.push({ url, init, samples: JSON.parse(String(init.body)).samples });
      return new Response(null, { status: 204 });
    },
    sendBeacon: null,
    device: () => "desktop",
    schedule: (run, ms) => {
      const t = { run, ms, live: true };
      timers.push(t);
      return () => {
        t.live = false;
      };
    },
    ...over,
  };
  const telemetry = createMotionTelemetry(env, options);
  const fire = () => {
    for (const t of timers.splice(0)) if (t.live) t.run();
  };
  return { telemetry, sent, timers, fire };
}

const settle = () => new Promise((r) => setTimeout(r, 0));

describe("motion telemetry", () => {
  test("batches samples and sends them once the 10 s timer fires", () => {
    const h = harness();
    h.telemetry.record("first_preview", 812.345);
    h.telemetry.record("warm_seek", 41);
    expect(h.sent).toHaveLength(0);
    expect(h.timers.filter((t) => t.live)).toHaveLength(1);
    expect(h.timers[0]?.ms).toBe(FLUSH_MS);
    h.fire();
    expect(h.sent).toHaveLength(1);
    expect(h.sent[0]?.url).toBe(TELEMETRY_PATH);
    expect(h.sent[0]?.init.method).toBe("POST");
    expect(h.sent[0]?.samples).toEqual([
      { metric: "first_preview", valueMs: 812.345, device: "desktop" },
      { metric: "warm_seek", valueMs: 41, device: "desktop" },
    ]);
    expect(h.telemetry.queued()).toHaveLength(0);
  });

  test("sends at 50 samples without waiting, and never more than 50 per call", () => {
    const h = harness();
    for (let i = 0; i < MAX_BATCH - 1; i++) h.telemetry.record("comment_ack", i);
    expect(h.sent).toHaveLength(0);
    h.telemetry.record("comment_ack", 49);
    expect(h.sent).toHaveLength(1);
    expect(h.sent[0]?.samples).toHaveLength(MAX_BATCH);
    // The pending timer was cancelled with the flush: nothing is sent twice.
    h.fire();
    expect(h.sent).toHaveLength(1);
    for (let i = 0; i < 120; i++) h.telemetry.record("pin_visible", i);
    h.fire();
    expect(h.sent.every((s) => s.samples.length <= MAX_BATCH)).toBe(true);
    expect(h.sent.flatMap((s) => s.samples)).toHaveLength(170);
  });

  test("operational sampling keeps one live frame in ten, distinct from the trial ledger", () => {
    const h = harness();
    for (let i = 0; i < 35; i++) h.telemetry.liveFrame(16);
    expect(h.telemetry.queued().map((s) => s.metric)).toEqual([
      "live_frame",
      "live_frame",
      "live_frame",
    ]);
    // The complete trial ledger still has every frame; sampling is only the sent analytics.
    expect(h.telemetry.trial().frames).toBe(35);
  });

  test("trial_counts_every_frame_and_threshold", () => {
    const h = harness({}, { sampling: "complete" });
    // One 33.31 ms outlier among ten frames is exactly 1/10 slow; the unrounded value is sent so
    // the server's threshold sees it. A 33.3 ms frame passes.
    const values = [33.31, ...Array(9).fill(20)];
    for (const ms of values) h.telemetry.liveFrame(ms);
    h.telemetry.flush();
    expect(h.sent[0]?.samples).toHaveLength(10);
    expect(h.sent[0]?.samples.map((s) => s.valueMs)).toEqual(values);
    expect(h.sent[0]?.samples.filter((s) => s.valueMs > SLOW_FRAME_MS)).toHaveLength(1);
    const summary = h.telemetry.trial();
    expect(summary).toMatchObject({
      frames: 10,
      slowFrames: 1,
      slowFraction: 0.1,
      overBudgetFrames: 1,
    });
    expect(summary.p95Ms).toBe(33.31);
    expect(summary.maxMs).toBe(33.31);

    const exact = createMotionTrial();
    for (let i = 0; i < 10; i++) exact.frame(33.3);
    expect(exact.summary().slowFrames).toBe(0);
    expect(exact.summary().slowFraction).toBe(0);
    const over = createMotionTrial();
    over.frame(33.3001);
    expect(over.summary().slowFrames).toBe(1);
    expect(over.summary().overBudgetFrames).toBe(1);
  });

  test("operational history is bounded; a controlled run starts/resets with every frame", () => {
    const h = harness();
    const total = OPERATIONAL_HISTORY_LIMIT + 250;
    for (let i = 0; i < total; i++) h.telemetry.liveFrame(i);
    const operational = h.telemetry.trial();
    expect(operational.frames).toBe(OPERATIONAL_HISTORY_LIMIT);
    expect(operational.maxMs).toBe(total - 1);
    expect(operational.p50Ms).not.toBeNull();
    // An explicit controlled run keeps every frame beyond the operational bound, then resets.
    h.telemetry.startTrial();
    for (let i = 0; i < total; i++) h.telemetry.liveFrame(i);
    h.telemetry.droppedFrame();
    h.telemetry.failedFrame();
    h.telemetry.pinVisible(PIN_VISIBLE_BUDGET_MS + 1);
    const trial = h.telemetry.trial();
    expect(trial.frames).toBe(total);
    expect(trial.maxMs).toBe(total - 1);
    expect(trial.dropped).toBe(1);
    expect(trial.failed).toBe(1);
    expect(trial.pinVisible).toMatchObject({ count: 1, overBudget: 1 });
    h.telemetry.resetTrial();
    expect(h.telemetry.trial()).toMatchObject({
      frames: 0,
      dropped: 0,
      failed: 0,
      pinVisible: { count: 0 },
    });
    // The explicit `complete` sampling option is also a controlled run with every frame.
    const complete = harness({}, { sampling: "complete" });
    for (let i = 0; i < total; i++) complete.telemetry.liveFrame(i);
    expect(complete.telemetry.trial().frames).toBe(total);
  });

  test("trial counts dropped, failed and confirmed-pause-to-visible-pin timings", () => {
    const h = harness({}, { sampling: "complete" });
    h.telemetry.liveFrame(25);
    h.telemetry.droppedFrame();
    h.telemetry.droppedFrame();
    h.telemetry.failedFrame();
    h.telemetry.pinVisible(40);
    h.telemetry.pinVisible(PIN_VISIBLE_BUDGET_MS + 1);
    h.telemetry.flush();
    const summary = h.telemetry.trial();
    expect(summary).toMatchObject({
      frames: 1,
      dropped: 2,
      failed: 1,
      pinVisible: { count: 2, overBudget: 1, p50Ms: 40, p95Ms: PIN_VISIBLE_BUDGET_MS + 1 },
    });
    // Operational payload keeps the privacy boundary: only metric, value and device.
    const payload = JSON.parse(String(h.sent[0]?.init.body)) as {
      samples: Record<string, unknown>[];
    };
    expect(payload.samples.some((s) => s.metric === "pin_visible")).toBe(true);
    for (const sample of payload.samples) {
      expect(Object.keys(sample).sort()).toEqual(["device", "metric", "valueMs"]);
    }
    expect(String(h.sent[0]?.init.body)).not.toContain("dropped");
  });

  test("the payload holds only metric, number and device: no ids, text or titles", () => {
    const h = harness({ device: () => "phone" });
    h.telemetry.record("compare_toggle", 120);
    h.telemetry.record("Sola launch" as MotionMetric, 10);
    h.telemetry.record("warm_seek", Number.NaN);
    h.telemetry.record("warm_seek", -4);
    h.telemetry.record("warm_seek", 12);
    h.telemetry.flush();
    const body = String(h.sent[0]?.init.body);
    expect(JSON.parse(body)).toEqual({
      samples: [
        { metric: "compare_toggle", valueMs: 120, device: "phone" },
        { metric: "warm_seek", valueMs: 12, device: "phone" },
      ],
    });
    expect(body).not.toContain("Sola");
    for (const sample of h.sent[0]?.samples ?? []) {
      expect(Object.keys(sample).sort()).toEqual(["device", "metric", "valueMs"]);
    }
  });

  test("a failed send is dropped silently: no throw, no retry, no growth", async () => {
    let calls = 0;
    let handled = false;
    const rejecting = harness({
      fetch: () => {
        calls += 1;
        const failed = Promise.reject(new TypeError("offline"));
        failed.catch(() => undefined);
        // A rejection nobody handles would surface as an error on the page.
        return {
          // biome-ignore lint/suspicious/noThenProperty: a thenable that records its handlers
          then: (ok?: unknown, err?: unknown) => {
            if (err) handled = true;
            return failed.then(ok as never, err as never);
          },
          catch: (err: unknown) => {
            handled = true;
            return failed.catch(err as never);
          },
        } as unknown as Promise<unknown>;
      },
    });
    rejecting.telemetry.record("warm_seek", 10);
    expect(() => rejecting.telemetry.flush()).not.toThrow();
    await settle();
    expect(handled).toBe(true);
    expect(rejecting.telemetry.queued()).toHaveLength(0);
    rejecting.fire();
    expect(calls).toBe(1);

    const throwing = harness({
      fetch: () => {
        throw new Error("blocked");
      },
      device: () => {
        throw new Error("no media queries");
      },
    });
    expect(() => throwing.telemetry.record("warm_seek", 10)).not.toThrow();
    expect(throwing.telemetry.queued()[0]?.device).toBe("desktop");
    expect(() => throwing.telemetry.flush()).not.toThrow();
    expect(() => throwing.telemetry.flushOnHide()).not.toThrow();
  });

  test("on pagehide a beacon carries the batch; a refused beacon falls back to keepalive fetch", async () => {
    const beacons: string[] = [];
    const h = harness({
      sendBeacon: (url, data) => {
        expect(url).toBe(TELEMETRY_PATH);
        expect(data.type).toStartWith("application/json");
        void data.text().then((t) => beacons.push(t));
        return true;
      },
    });
    h.telemetry.record("first_preview", 900);
    h.telemetry.flushOnHide();
    await settle();
    expect(h.sent).toHaveLength(0);
    expect(JSON.parse(beacons[0] ?? "{}").samples).toHaveLength(1);

    const refused = harness({ sendBeacon: () => false });
    refused.telemetry.record("first_preview", 900);
    refused.telemetry.flushOnHide();
    expect(refused.sent).toHaveLength(1);
    expect(refused.sent[0]?.init.keepalive).toBe(true);
  });

  test("a phone is a coarse pointer at 728 CSS px or narrower", () => {
    expect(deviceClass(true, 390)).toBe("phone");
    expect(deviceClass(true, 728)).toBe("phone");
    expect(deviceClass(true, 729)).toBe("desktop");
    expect(deviceClass(false, 390)).toBe("desktop");
  });
});
