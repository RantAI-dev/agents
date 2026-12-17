import { describe, expect, test } from "bun:test";
import { type AdapterEvent, type AdapterHost, createMotionAdapter } from "./adapter";
import { reviewFilm } from "./testScenes";
import { overlaysAllowed, presentationBelongsTo, shouldRepaintForResize } from "./useMotionStage";
import type { PaintMode } from "./workerProtocol";

// F06: a pin binds to the picture actually on screen. The host here paints only when the test
// lands a paint, in the order the test chooses, and records what the canvas shows.

interface Paint {
  frame: number;
  mode: PaintMode;
  token: number | undefined;
  open: boolean;
  cancelled: boolean;
  land: (exact?: boolean) => void;
  fail: () => void;
}

const film = reviewFilm();
const flush = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

function slowHost(options: { holdPrepare?: boolean } = {}) {
  let now = 0;
  let handle = 1;
  const ticks = new Map<number, () => void>();
  const paints: Paint[] = [];
  const dropped: { frame: number; mode: PaintMode }[] = [];
  const prepareResolvers: (() => void)[] = [];
  const canvas = { frame: -1 };
  const host: AdapterHost = {
    paint: (_s, frame, mode, token) =>
      new Promise((resolve, reject) => {
        const p: Paint = {
          frame,
          mode,
          token,
          open: true,
          cancelled: false,
          land: (exact = true) => {
            p.open = false;
            // A superseded paint never reaches the canvas, even if its host promise settles late.
            if (p.cancelled) {
              resolve({ exact });
              return;
            }
            canvas.frame = frame;
            resolve({ exact });
          },
          fail: () => {
            p.open = false;
            reject({ code: "paint_failed" });
          },
        };
        paints.push(p);
      }),
    prepare: () =>
      options.holdPrepare
        ? new Promise<void>((resolve) => prepareResolvers.push(resolve))
        : Promise.resolve(),
    discardPaint: (token) => {
      for (const p of paints) {
        if (p.open && p.token === token) {
          p.cancelled = true;
          p.open = false;
        }
      }
    },
    dropped: (frame, mode) => dropped.push({ frame, mode }),
    now: () => now,
    requestFrame: (cb) => {
      ticks.set(handle, cb);
      return handle++;
    },
    cancelFrame: (h) => ticks.delete(h),
  };
  const open = () => paints.filter((p) => p.open && !p.cancelled);
  return {
    host,
    canvas,
    open,
    dropped,
    releasePrepare: () => prepareResolvers.shift()?.(),
    painted: () => paints.map((p) => p.frame),
    /** Lands the newest open paint, as a fast paint overtaking a slow one would. */
    landNewest: async (exact = true) => {
      open().at(-1)?.land(exact);
      await flush();
    },
    landOldest: async (exact = true) => {
      open()[0]?.land(exact);
      await flush();
    },
    tick: (ms: number) => {
      now += ms;
      const due = [...ticks.values()];
      ticks.clear();
      for (const cb of due) cb();
    },
  };
}

async function paused(at: number) {
  const h = slowHost();
  const adapter = createMotionAdapter(h.host);
  const events: AdapterEvent[] = [];
  adapter.subscribe((e) => events.push(e));
  adapter.load({ buildKey: "p:1", version: 1, generation: 1, scene: film });
  await flush();
  await h.landOldest();
  adapter.seek(at, 1);
  await h.landOldest();
  return { ...h, adapter, events };
}

describe("F06 a pin binds to the frame on screen", () => {
  test("positive control: paused on 72, the pin is frame 72 at once, as painted", async () => {
    const { adapter, canvas } = await paused(72);
    const frozen = adapter.freeze(2);
    expect(frozen).toMatchObject({ frame: 72, exact: true, geometryRevision: 1 });
    expect(canvas.frame).toBe(72);
    expect(await adapter.whenSettled()).toEqual(frozen);
  });

  test("a slow paint then a fast one: no pin until the newest seek is on screen", async () => {
    const h = await paused(72);
    h.adapter.seek(159, 2);
    h.adapter.seek(212, 3);
    expect(h.adapter.freeze(4)).toBeNull();
    let bound: unknown = "waiting";
    void h.adapter.whenSettled().then((p) => {
      bound = p;
    });
    // 159 was superseded before it reached the canvas: only 212 paints and settles.
    expect(h.open().map((p) => p.frame)).toEqual([212]);
    expect(h.adapter.freeze(5)).toBeNull();
    expect(bound).toBe("waiting");
    await h.landOldest();
    expect(bound).toMatchObject({ frame: 212, exact: true });
    expect(h.canvas.frame).toBe(212);
    expect(h.adapter.freeze(6)?.frame).toBe(212);
  });

  test("a click waiting on a paint is dropped when a newer seek overtakes it", async () => {
    const h = await paused(72);
    h.adapter.seek(159, 2);
    expect(h.adapter.freeze(3)).toBeNull();
    const bound = h.adapter.whenSettled();
    h.adapter.seek(300, 4);
    while (h.open().length > 0) await h.landOldest();
    // Never the frame it waited for once a later one is coming, and never the later one either.
    expect(await bound).toBeNull();
    expect(h.adapter.settled()?.frame).toBe(300);
  });

  test("a seek during playback: the pause completes that seek and pins it exactly", async () => {
    const h = await paused(0);
    h.adapter.play(1);
    h.tick(100);
    await h.landOldest();
    h.tick(100);
    h.adapter.seek(159, 5);
    expect(h.adapter.freeze(6)).toBeNull();
    const bound = h.adapter.whenSettled();
    while (h.open().length > 0) await h.landOldest();
    const pin = await bound;
    expect(pin).toMatchObject({ frame: 159, exact: true });
    expect(h.canvas.frame).toBe(159);
    expect(h.adapter.settled()?.frame).toBe(h.canvas.frame);
  });

  test("a pause right after play keeps the seek already painting and pins it", async () => {
    const h = await paused(72);
    h.adapter.seek(120, 2);
    h.adapter.play(1);
    h.tick(200);
    expect(h.adapter.freeze(3)).toBeNull();
    const bound = h.adapter.whenSettled();
    while (h.open().length > 0) await h.landOldest();
    expect(await bound).toMatchObject({ frame: 120, exact: true });
    expect(h.canvas.frame).toBe(120);
  });

  test("a fast-path picture never pins: the engine repaints that frame first", async () => {
    const h = await paused(0);
    h.adapter.play(1);
    h.tick(1000);
    await h.landOldest(false);
    const shown = h.canvas.frame;
    expect(h.adapter.freeze(3)).toBeNull();
    const bound = h.adapter.whenSettled();
    await h.landOldest();
    expect(await bound).toMatchObject({ frame: shown, exact: true });
    expect(h.open()).toHaveLength(0);
  });

  test("a paused picture the engine didn't draw never pins; its exact repaint does", async () => {
    const h = await paused(72);
    h.adapter.seek(80, 2);
    await h.landOldest(false);
    expect(h.canvas.frame).toBe(80);
    expect(h.adapter.settled()).toBeNull();
    expect(h.adapter.freeze(3)).toBeNull();
    await h.landOldest();
    expect(h.adapter.settled()).toMatchObject({ frame: 80, exact: true });
  });

  test("a click still waiting when the player goes away is answered with nothing", async () => {
    const h = await paused(72);
    h.adapter.seek(90, 2);
    const bound = h.adapter.whenSettled();
    h.adapter.dispose();
    expect(await bound).toBeNull();
  });

  test("out of order: the old build's late paint and a newer request change nothing", async () => {
    const h = await paused(72);
    h.adapter.seek(10, 2);
    const before = h.adapter.whenSettled();
    h.adapter.load({ buildKey: "p:2", version: 2, generation: 2, scene: film });
    expect(await before).toBeNull();
    await flush();
    // The old build's paint of 10 lands after the new build has started its own.
    await h.landOldest();
    expect(
      h.events.filter((e) => e.type === "presented" && e.geometryRevision === 1 && e.frame === 10),
    ).toEqual([]);
    h.adapter.seek(20, 3);
    while (h.open().length > 0) await h.landNewest();
    expect(h.adapter.settled()).toMatchObject({ frame: 20, geometryRevision: 2 });
    expect(h.canvas.frame).toBe(20);
    const late = h.events.filter((e) => e.type === "presented").at(-1);
    expect(late).toMatchObject({ frame: 20, geometryRevision: 2 });
  });

  test("a failed seek leaves nothing to pin, and later seeks paint nothing", async () => {
    const h = await paused(72);
    h.adapter.seek(159, 2);
    const waitingClick = h.adapter.whenSettled();
    h.open()[0]?.fail();
    await flush();
    expect(await waitingClick).toBeNull();
    expect(h.events.at(-1)).toEqual({ type: "failed", reason: "paint_failed" });
    expect(h.adapter.freeze(3)).toBeNull();
    expect(await h.adapter.whenSettled()).toBeNull();
    h.adapter.seek(200, 4);
    expect(h.open()).toHaveLength(0);
    expect(h.canvas.frame).toBe(72);
  });
});

describe("N04 pending seek playback and settled presentation", () => {
  test("pending_seek_play_uses_latest_exact_frame", async () => {
    const h = await paused(170);
    const before = h.events.length;
    const presented: number[] = [];
    const unsubscribe = h.adapter.subscribe((e) => {
      if (e.type === "presented") presented.push(e.frame);
    });
    h.adapter.seek(159, 2);
    h.adapter.play(1, { start: 159, endExclusive: 213 }, false);
    // While paused on 170, the pending exact seek 159 is the first playback frame, not 170.
    expect(h.open().map((p) => [p.frame, p.mode])).toEqual([[159, "exact"]]);
    await h.landOldest();
    expect(h.canvas.frame).toBe(159);
    expect(h.events.slice(before).find((e) => e.type === "presented")).toMatchObject({
      frame: 159,
      exact: true,
    });
    const playing = () => h.events.filter((e) => e.type === "playback").at(-1)?.playing === true;
    let guard = 0;
    while (playing() && guard < 120) {
      h.tick(1000 / 30);
      while (h.open().length > 0) await h.landOldest();
      guard += 1;
    }
    while (h.open().length > 0) await h.landOldest();
    unsubscribe();
    expect(playing()).toBe(false);
    expect(h.canvas.frame).toBe(212);
    expect(presented[0]).toBe(159);
    expect(presented[1]).toBe(160);
    expect(presented.at(-1)).toBe(212);
    expect(presented).not.toContain(213);
    expect(h.painted().every((f) => f <= 212)).toBe(true);
    expect(h.adapter.freeze(200)).toMatchObject({ frame: 212, exact: true });

    const settled = await paused(72);
    expect(settled.adapter.freeze(3)).toMatchObject({ frame: 72, exact: true });
  });

  test("live playback publishes every landed current-generation paint while ticks queue", async () => {
    const h = await paused(72);
    const presented: number[] = [];
    h.adapter.subscribe((e) => {
      if (e.type === "presented") presented.push(e.frame);
    });
    h.adapter.play(1);
    h.tick(40);
    const shown: number[] = [];
    for (let i = 0; i < 6; i++) {
      h.tick(40);
      await h.landOldest();
      shown.push(h.canvas.frame);
    }
    // The reported reproduction: painted and presented frames move with the canvas, never all 72.
    expect(shown.every((f) => f > 72)).toBe(true);
    expect(presented).toEqual(shown);
    expect(h.adapter.settled()).toBeNull();
    // Pausing then repaints the actually visible frame exactly; the stale scheduled tick is dropped.
    h.tick(40);
    const pending = h.open().map((p) => p.frame);
    h.adapter.pause();
    expect(h.adapter.freeze(900)).toBeNull();
    expect(h.open().map((p) => p.frame)).toEqual([h.canvas.frame]);
    expect(pending).not.toContain(999);
    await h.landOldest();
    expect(h.adapter.settled()).toMatchObject({ frame: h.canvas.frame, exact: true });
    expect(h.canvas.frame).toBe(shown.at(-1) as number);
  });

  test("a slow pause cancels a superseded live paint and keeps the visible frame", async () => {
    const h = await paused(0);
    h.adapter.play(1);
    h.tick(100);
    await h.landOldest();
    const visible = h.canvas.frame;
    expect(visible).toBe(3);
    h.tick(100);
    expect(h.open().map((p) => [p.frame, p.mode])).toEqual([[6, "live"]]);
    expect(h.adapter.freeze(10)).toBeNull();
    // The unshown 6 is cancelled, and the exact repaint targets the frame that was visible.
    expect(h.open().map((p) => [p.frame, p.mode])).toEqual([[3, "exact"]]);
    await h.landOldest();
    expect(h.canvas.frame).toBe(visible);
    expect(h.adapter.settled()).toMatchObject({ frame: 3, exact: true });
  });

  test("resize repaints only a paused exact picture and keeps live playback's frame", () => {
    const exact = { token: 1, seq: 1, frame: 72, geometryRevision: 1, exact: true };
    expect(shouldRepaintForResize(exact, false)).toBe(72);
    expect(shouldRepaintForResize({ ...exact, exact: false }, false)).toBeNull();
    expect(shouldRepaintForResize(exact, true)).toBeNull();
    expect(shouldRepaintForResize(null, false)).toBeNull();
    // A newer seek still pending is the frame a resize must resubmit, never the last shown 72.
    expect(shouldRepaintForResize(exact, false, 159)).toBe(159);
    expect(shouldRepaintForResize(exact, false, 212)).toBe(212);
    expect(shouldRepaintForResize(null, false, 159)).toBe(159);
    expect(shouldRepaintForResize(exact, true, 159)).toBeNull();
  });

  test("a new build keeps the prior complete picture until it is ready", async () => {
    const h = slowHost({ holdPrepare: true });
    const adapter = createMotionAdapter(h.host);
    const events: AdapterEvent[] = [];
    adapter.subscribe((e) => events.push(e));
    adapter.load({ buildKey: "p:1", version: 1, generation: 1, scene: film });
    h.releasePrepare();
    await flush();
    await h.landOldest();
    adapter.seek(72, 1);
    await h.landOldest();
    const before = events.filter((e) => e.type === "presented").length;
    adapter.seek(159, 2);
    adapter.load({ buildKey: "p:2", version: 2, generation: 2, scene: film });
    expect(h.canvas.frame).toBe(72);
    expect(h.open()).toHaveLength(0);
    expect(events.filter((e) => e.type === "presented")).toHaveLength(before);
    // The old requested paint never reaches display; the new build paints its own pending frame.
    await h.landOldest();
    expect(h.canvas.frame).toBe(72);
    h.releasePrepare();
    await flush();
    await h.landOldest();
    expect(h.canvas.frame).toBe(72);
    expect(events.filter((e) => e.type === "presented").at(-1)).toMatchObject({
      frame: 72,
      geometryRevision: 2,
      exact: true,
    });
  });

  test("an old build's paint is suppressed before the new build is ready", async () => {
    const h = slowHost({ holdPrepare: true });
    const adapter = createMotionAdapter(h.host);
    const events: AdapterEvent[] = [];
    adapter.subscribe((e) => events.push(e));
    adapter.load({ buildKey: "p:1", version: 1, generation: 1, scene: film });
    h.releasePrepare();
    await flush();
    await h.landOldest();
    const before = events.filter((e) => e.type === "presented").length;

    adapter.seek(10, 2);
    adapter.load({ buildKey: "p:2", version: 2, generation: 2, scene: film });
    // The old build's in-flight seek is suppressed at display, not merely hidden from events.
    expect(h.open()).toHaveLength(0);
    expect(h.canvas.frame).toBe(0);
    expect(events.filter((e) => e.type === "presented")).toHaveLength(before);
    expect(adapter.settled()).toBeNull();

    h.releasePrepare();
    await flush();
    await h.landOldest();
    expect(h.canvas.frame).toBe(0);
    expect(events.filter((e) => e.type === "presented").at(-1)).toMatchObject({
      frame: 0,
      geometryRevision: 2,
    });
  });

  test("a superseded slow seek is suppressed at display and never presented", async () => {
    const h = await paused(72);
    const before = h.events.filter((e) => e.type === "presented").length;
    h.adapter.seek(159, 2);
    h.adapter.seek(212, 3);
    // The superseded seek is cancelled before it paints; only the newest target is queued.
    expect(h.open().map((p) => p.frame)).toEqual([212]);
    await h.landOldest();
    expect(h.canvas.frame).toBe(212);
    expect(h.adapter.settled()).toMatchObject({ frame: 212, exact: true });
    expect(h.events.filter((e) => e.type === "presented")).toHaveLength(before + 1);
    expect(h.events.filter((e) => e.type === "presented").at(-1)).toMatchObject({
      frame: 212,
      exact: true,
    });
    // A positive control: a lone slow seek still paints and settles at 159.
    const one = await paused(72);
    one.adapter.seek(159, 2);
    await one.landOldest();
    expect(one.canvas.frame).toBe(159);
    expect(one.adapter.settled()).toMatchObject({ frame: 159, exact: true });

    const exact = {
      status: "ready" as const,
      reason: null,
      frame: 212,
      playing: false,
      exact: true,
      pending: false,
      buildKey: "p:1",
      version: 1,
      slotKey: "p:1:1",
      generation: 1,
    };
    expect(overlaysAllowed(exact, "p:1", 1)).toBe(true);
    expect(overlaysAllowed({ ...exact, pending: true }, "p:1", 1)).toBe(false);
    expect(overlaysAllowed({ ...exact, exact: false }, "p:1", 1)).toBe(false);
    expect(overlaysAllowed(exact, "p:2", 1)).toBe(false);
    expect(overlaysAllowed(exact, "p:1", 2)).toBe(false);
    expect(overlaysAllowed({ ...exact, status: "failed" }, "p:1", 1)).toBe(false);
    expect(presentationBelongsTo(2, 2)).toBe(true);
    expect(presentationBelongsTo(1, 2)).toBe(false);
    expect(presentationBelongsTo(2, null)).toBe(false);
  });
});

describe("N12 adapter frame accounting", () => {
  test("a queued request replaced before painting is reported dropped; a failed paint reports", async () => {
    const h = await paused(72);
    h.adapter.seek(10, 2);
    h.adapter.seek(20, 3);
    h.adapter.seek(30, 4);
    expect(h.dropped).toEqual([
      { frame: 10, mode: "exact" },
      { frame: 20, mode: "exact" },
    ]);
    expect(h.open().map((p) => p.frame)).toEqual([30]);
    await h.landOldest();
    expect(h.adapter.settled()?.frame).toBe(30);
    h.adapter.seek(159, 5);
    h.open()[0]?.fail();
    await flush();
    expect(h.events.at(-1)).toEqual({ type: "failed", reason: "paint_failed" });
  });
});
