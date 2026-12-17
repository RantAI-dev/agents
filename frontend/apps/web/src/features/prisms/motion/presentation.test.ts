import { describe, expect, test } from "bun:test";
import { type AdapterEvent, type AdapterHost, createMotionAdapter } from "./adapter";
import { reviewFilm } from "./testScenes";
import type { PaintMode } from "./workerProtocol";

// F06: a pin binds to the picture actually on screen. The host here paints only when the test
// lands a paint, in the order the test chooses, and records what the canvas shows.

interface Paint {
  frame: number;
  mode: PaintMode;
  open: boolean;
  land: (exact?: boolean) => void;
  fail: () => void;
}

const film = reviewFilm();
const flush = async () => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

function slowHost() {
  let now = 0;
  let handle = 1;
  const ticks = new Map<number, () => void>();
  const paints: Paint[] = [];
  const canvas = { frame: -1 };
  const host: AdapterHost = {
    paint: (_s, frame, mode) =>
      new Promise((resolve, reject) => {
        const p: Paint = {
          frame,
          mode,
          open: true,
          land: (exact = true) => {
            p.open = false;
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
    prepare: () => Promise.resolve(),
    now: () => now,
    requestFrame: (cb) => {
      ticks.set(handle, cb);
      return handle++;
    },
    cancelFrame: (h) => ticks.delete(h),
  };
  const open = () => paints.filter((p) => p.open);
  return {
    host,
    canvas,
    open,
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
    await h.landOldest();
    // 159 reached the screen, but 212 is queued behind it: still nothing to pin.
    expect(h.canvas.frame).toBe(159);
    expect(h.adapter.settled()).toBeNull();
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
