import { describe, expect, test } from "bun:test";
import fixture from "../../../../../../../tests/fixtures/motion-scenes.json";
import { type AdapterEvent, type AdapterHost, createInProcessAdapter } from "./adapter";
import {
  clampFrame,
  clampRange,
  formatTime,
  frameSeconds,
  keyAction,
  playStart,
  startClock,
  stepFrame,
  tick,
} from "./playback";
import type { MotionScene } from "./scene";

const FILM = { start: 0, endExclusive: 360 };

describe("frame arithmetic", () => {
  test("a 12-second film has frames 0–359 and stepping stays inside them", () => {
    expect(clampFrame(-1, 360)).toBe(0);
    expect(clampFrame(360, 360)).toBe(359);
    expect(clampFrame(Number.NaN, 360)).toBe(0);
    expect(stepFrame(0, -1, 360)).toBe(0);
    expect(stepFrame(10, 1, 360)).toBe(11);
    expect(stepFrame(350, 30, 360)).toBe(359);
    expect(stepFrame(20, -30, 360)).toBe(0);
  });

  test("times read as the spec writes them", () => {
    expect(frameSeconds(72, 30)).toBe("2.400");
    expect(formatTime(72, 30)).toBe("0:02.40");
    expect(formatTime(359, 30)).toBe("0:11.97");
    expect(formatTime(1800, 30)).toBe("1:00.00");
    expect(frameSeconds(213 - 159, 30)).toBe("1.800");
  });

  test("a range is kept inside the film; an empty one plays the whole film", () => {
    expect(clampRange({ start: 159, endExclusive: 213 }, 360)).toEqual({
      start: 159,
      endExclusive: 213,
    });
    expect(clampRange({ start: 300, endExclusive: 900 }, 360)).toEqual({
      start: 300,
      endExclusive: 360,
    });
    expect(clampRange({ start: 50, endExclusive: 50 }, 360)).toEqual(FILM);
    expect(clampRange(null, 360)).toEqual(FILM);
  });

  test("play resumes mid-film but restarts from the range start once at its end", () => {
    expect(playStart(120, FILM)).toBe(120);
    expect(playStart(359, FILM)).toBe(0);
    expect(playStart(10, { start: 159, endExclusive: 213 })).toBe(159);
    expect(playStart(212, { start: 159, endExclusive: 213 })).toBe(159);
  });
});

describe("the frame clock", () => {
  const clock = startClock(0, 1000, 1);

  test("frame = floor(elapsed · fps · rate)", () => {
    expect(tick(clock, 1000, 30, FILM, false)).toEqual({ frame: 0, ended: false });
    expect(tick(clock, 1000 + 2400, 30, FILM, false)).toEqual({ frame: 72, ended: false });
    expect(tick(clock, 1000 + 2399, 30, FILM, false).frame).toBe(71);
    expect(tick(startClock(0, 1000, 2), 1000 + 1200, 30, FILM, false).frame).toBe(72);
    expect(tick(startClock(0, 1000, 0.5), 1000 + 4800, 30, FILM, false).frame).toBe(72);
  });

  test("the end pauses on the last real frame", () => {
    expect(tick(clock, 1000 + 12_000, 30, FILM, false)).toEqual({ frame: 359, ended: true });
    expect(tick(clock, 1000 + 60_000, 30, FILM, false)).toEqual({ frame: 359, ended: true });
  });

  test("a loop wraps within its range and never ends", () => {
    const range = { start: 159, endExclusive: 213 };
    const c = startClock(159, 0, 1);
    expect(tick(c, 1800, 30, range, true)).toEqual({ frame: 159, ended: false });
    expect(tick(c, 1800 + 100, 30, range, true)).toEqual({ frame: 162, ended: false });
    expect(tick(c, 1800, 30, range, false)).toEqual({ frame: 212, ended: true });
  });
});

describe("keys", () => {
  test("section 4 keyboard map", () => {
    expect(keyAction(" ", false)).toEqual({ kind: "toggle" });
    expect(keyAction("ArrowLeft", false)).toEqual({ kind: "step", seconds: false, delta: -1 });
    expect(keyAction("ArrowRight", true)).toEqual({ kind: "step", seconds: true, delta: 1 });
    expect(keyAction("Home", false)).toEqual({ kind: "edge", end: false });
    expect(keyAction("End", false)).toEqual({ kind: "edge", end: true });
    expect(keyAction("c", false)).toBeNull();
  });
});

const scene = fixture.validation[0]?.scene as unknown as MotionScene;

function fakeHost() {
  let now = 0;
  let next = 1;
  const queued = new Map<number, () => void>();
  const painted: number[] = [];
  let release: () => void = () => undefined;
  const host: AdapterHost = {
    paint: (_s, frame) => painted.push(frame),
    prepare: () =>
      new Promise<void>((resolve) => {
        release = resolve;
      }),
    now: () => now,
    requestFrame: (cb) => {
      queued.set(next, cb);
      return next++;
    },
    cancelFrame: (h) => queued.delete(h),
  };
  const advance = async (ms: number) => {
    now += ms;
    const due = [...queued.values()];
    queued.clear();
    for (const cb of due) cb();
  };
  return { host, painted, advance, ready: async () => release() };
}

describe("the in-process adapter", () => {
  async function loaded() {
    const fake = fakeHost();
    const adapter = createInProcessAdapter(fake.host);
    const events: AdapterEvent[] = [];
    adapter.subscribe((e) => events.push(e));
    adapter.load({ buildKey: "b", version: 1, generation: 1, scene });
    await fake.ready();
    await Promise.resolve();
    return { ...fake, adapter, events };
  }

  test("nothing is painted before ready; then frame 0 is presented", async () => {
    const fake = fakeHost();
    const adapter = createInProcessAdapter(fake.host);
    const events: AdapterEvent[] = [];
    adapter.subscribe((e) => events.push(e));
    adapter.load({ buildKey: "b", version: 1, generation: 1, scene });
    adapter.seek(40, 1);
    expect(fake.painted).toEqual([]);
    await fake.ready();
    await Promise.resolve();
    expect(events[0]).toEqual({
      type: "ready",
      fps: 30,
      durationFrames: 90,
      dimensions: { width: 1920, height: 1080 },
    });
    expect(events[1]).toEqual({ type: "presented", seq: 1, frame: 40, geometryRevision: 1 });
  });

  test("an older seek never commits over a newer one", async () => {
    const { adapter, events } = await loaded();
    adapter.seek(10, 5);
    adapter.seek(20, 4);
    expect(events.filter((e) => e.type === "presented").at(-1)).toMatchObject({
      seq: 5,
      frame: 10,
    });
  });

  test("playback presents each new frame and ends paused on the last real one", async () => {
    const { adapter, events, advance, painted } = await loaded();
    adapter.play(1);
    expect(events.at(-1)).toEqual({ type: "playback", playing: true });
    await advance(1000);
    expect(painted.at(-1)).toBe(30);
    await advance(5000);
    expect(painted.at(-1)).toBe(89);
    expect(events.at(-1)).toEqual({ type: "playback", playing: false });
  });

  test("freeze stops playback and confirms the picture on screen", async () => {
    const { adapter, advance } = await loaded();
    adapter.play(1);
    await advance(500);
    const frozen = adapter.freeze(9);
    expect(frozen).toEqual({ seq: 9, frame: 15, geometryRevision: 1 });
    await advance(500);
    expect(adapter.freeze(9)?.frame).toBe(15);
  });

  test("a stale load is ignored and a failed one reports", async () => {
    const fake = fakeHost();
    fake.host.prepare = () => Promise.reject(new Error("x"));
    const adapter = createInProcessAdapter(fake.host);
    const events: AdapterEvent[] = [];
    adapter.subscribe((e) => events.push(e));
    adapter.load({ buildKey: "b", version: 2, generation: 2, scene });
    adapter.load({ buildKey: "a", version: 1, generation: 1, scene });
    await Promise.resolve();
    await Promise.resolve();
    expect(events).toEqual([{ type: "failed", reason: "assets" }]);
  });
});
