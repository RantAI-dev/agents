import { describe, expect, test } from "bun:test";
import {
  FLUSH_MS,
  MAX_BATCH,
  type MotionMetric,
  TELEMETRY_PATH,
  type TelemetryEnv,
  createMotionTelemetry,
  deviceClass,
} from "./telemetry";

interface Sent {
  url: string;
  init: RequestInit;
  samples: { metric: string; valueMs: number; device: string }[];
}

function harness(over: Partial<TelemetryEnv> = {}) {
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
  const telemetry = createMotionTelemetry(env);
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
      { metric: "first_preview", valueMs: 812.3, device: "desktop" },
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

  test("keeps one live frame in ten", () => {
    const h = harness();
    for (let i = 0; i < 35; i++) h.telemetry.liveFrame(16);
    expect(h.telemetry.queued().map((s) => s.metric)).toEqual([
      "live_frame",
      "live_frame",
      "live_frame",
    ]);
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
