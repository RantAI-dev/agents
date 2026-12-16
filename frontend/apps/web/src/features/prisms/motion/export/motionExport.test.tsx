import { describe, expect, test } from "bun:test";
import type { MotionExportDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json, mockApi } from "../../../../lib/testing";
import { memoryStorage } from "../testScenes";
import { MotionExportView } from "./MotionExportPanel";
import { expiryLabel, percentOf } from "./exportModel";
import { createExportStore } from "./exportStore";

const PRISM = "0190b2c4-0000-7000-8000-0000000000aa";
const JOB = "0190b2c4-0000-7000-8000-0000000000bb";
const NOW = Date.parse("2026-12-17T08:00:00.000Z");

function job(patch: Partial<MotionExportDto> = {}): MotionExportDto {
  return {
    id: JOB,
    prismId: PRISM,
    version: 3,
    format: "mp4",
    profile: "delivery1080",
    status: "queued",
    stage: null,
    hasAudio: false,
    buildKey: "bk",
    engineFingerprint: "ef",
    attempts: 1,
    completedFrames: 0,
    frameCount: 360,
    error: null,
    outputSha256: null,
    outputBytes: null,
    outputDurationMs: null,
    expiresAt: null,
    retryAfterMs: 1000,
    createdAt: "2026-12-17T08:00:00.000Z",
    updatedAt: "2026-12-17T08:00:00.000Z",
    startedAt: null,
    completedAt: null,
    ...patch,
  };
}

interface Script {
  create?: (req: SeenRequest) => Response;
  polls?: MotionExportDto[];
  cancel?: () => Response;
  download?: () => Response;
}

function harness(script: Script = {}, storage = memoryStorage()) {
  const polls = [...(script.polls ?? [])];
  let current = job();
  const { api, seen } = mockApi((req) => {
    if (req.method === "POST" && req.path === `/v1/prisms/${PRISM}/versions/3/exports`) {
      return script.create ? script.create(req) : json(current, 202);
    }
    if (req.method === "GET" && req.path === `/v1/prisms/${PRISM}/exports/${JOB}`) {
      const next = polls.shift();
      if (next) current = next;
      return json(current);
    }
    if (req.method === "DELETE")
      return script.cancel ? script.cancel() : new Response(null, { status: 204 });
    if (req.method === "GET" && req.path.endsWith("/download")) {
      return script.download
        ? script.download()
        : new Response(new Uint8Array([0, 0, 0, 24]), {
            status: 200,
            headers: {
              "Content-Type": "video/mp4",
              "Content-Disposition": 'attachment; filename="sola-v3.mp4"',
            },
          });
    }
    return errorEnvelope(404, "not_found", "Not found");
  });
  const timers: { run: () => void; ms: number }[] = [];
  const saved: { size: number; name: string }[] = [];
  const said: string[] = [];
  let visible = true;
  const store = createExportStore(() => ({
    api,
    prismId: PRISM,
    schedule: (run, ms) => {
      const t = { run, ms };
      timers.push(t);
      return () => {
        const i = timers.indexOf(t);
        if (i >= 0) timers.splice(i, 1);
      };
    },
    storage,
    save: (blob, name) => saved.push({ size: blob.size, name }),
    visible: () => visible,
    now: () => NOW,
    announce: (m) => said.push(m),
  }));
  const tick = async () => {
    const t = timers.shift();
    t?.run();
    for (let i = 0; i < 4; i++) await new Promise((r) => setTimeout(r, 0));
  };
  const html = (version = 3) =>
    renderToStaticMarkup(
      <MotionExportView
        view={store.getSnapshot()}
        store={store}
        version={version}
        audioOptions={[]}
        now={NOW}
      />,
    );
  return {
    store,
    seen,
    timers,
    saved,
    said,
    storage,
    tick,
    html,
    hide: () => {
      visible = false;
    },
  };
}

describe("MP4 export", () => {
  test("names the saved version, offers both profiles and says review marks stay out", () => {
    const h = harness();
    const html = h.html();
    expect(html).toContain("Renders v3 as saved. Comments and pins are never in the video.");
    expect(html).toContain("720p proof");
    expect(html).toContain("1080p");
    expect(html).toContain("Export v3");
    // Without licensed audio to offer, no empty audio control is shown.
    expect(html).not.toContain("Audio");
  });

  test("starts one job with an idempotency key, follows its stages and frames, then downloads", async () => {
    const h = harness({
      polls: [
        job({ status: "running", stage: "rendering", completedFrames: 144, retryAfterMs: 2000 }),
        job({ status: "running", stage: "encoding", completedFrames: 360 }),
        job({
          status: "succeeded",
          stage: null,
          completedFrames: 360,
          outputBytes: 4_404_019,
          outputDurationMs: 12_000,
          expiresAt: "2026-12-24T08:00:00.000Z",
          retryAfterMs: null,
        }),
      ],
    });
    const off = h.store.attach();
    h.store.setProfile("delivery1080");
    await h.store.start(3);
    const create = h.seen.find((r) => r.method === "POST");
    expect(create?.body).toEqual({ format: "mp4", profile: "delivery1080" });
    expect(create?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(h.storage.data.get(`rantai.motion-export:${PRISM}`)).toBe(JOB);
    expect(h.html()).toContain("Waiting to start");

    await h.tick();
    let html = h.html();
    expect(html).toContain('aria-current="step">Rendering frames');
    expect(html).toContain("144 / 360 frames");
    expect(html).toContain('value="40"');
    expect(h.timers.map((t) => t.ms)).toEqual([2000]);
    await h.tick();
    expect(h.html()).toContain('aria-current="step">Encoding MP4');
    await h.tick();
    off();
    html = h.html();
    expect(html).toContain("MP4 ready");
    expect(html).toContain("v3 · 1080p · 12.0 s · 4.2 MB · silent");
    expect(html).toContain(`Download it ${expiryLabel("2026-12-24T08:00:00.000Z")}.`);
    expect(h.said).toContain("MP4 of v3 is ready to download.");

    await h.store.download();
    const dl = h.seen.find((r) => r.path.endsWith("/download"));
    expect(dl?.path).toBe(`/v1/prisms/${PRISM}/exports/${JOB}/download`);
    expect(h.saved).toEqual([{ size: 4, name: "sola-v3.mp4" }]);
  });

  test("a lost reply retries with the same key; a new request gets a new one", async () => {
    let fail = true;
    const h = harness({
      create: () => {
        if (fail) {
          fail = false;
          throw new TypeError("network down");
        }
        return json(job(), 202);
      },
    });
    await h.store.start(3);
    expect(h.store.getSnapshot().problem).toEqual({ kind: "offline" });
    await h.store.start(3);
    const keys = h.seen
      .filter((r) => r.method === "POST")
      .map((r) => r.headers.get("Idempotency-Key"));
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1] ?? "missing");
  });

  test("cancel ends the job and nothing is offered for download", async () => {
    const h = harness({
      polls: [
        job({ status: "running", stage: "rendering", completedFrames: 30 }),
        job({ status: "cancelled", stage: null, retryAfterMs: null }),
      ],
    });
    const off = h.store.attach();
    await h.store.start(3);
    await h.tick();
    expect(h.html()).toContain("Cancel export");
    await h.store.cancel();
    off();
    expect(h.seen.some((r) => r.method === "DELETE")).toBe(true);
    const html = h.html();
    expect(html).toContain("Export cancelled");
    expect(html).not.toContain("Download MP4");
    expect(h.timers).toHaveLength(0);
  });

  test("a cancel that loses to completion shows the finished file", async () => {
    const h = harness({
      cancel: () => errorEnvelope(409, "conflict", "Conflict"),
      polls: [job({ status: "succeeded", retryAfterMs: null, outputBytes: 10 })],
    });
    await h.store.start(3);
    await h.store.cancel();
    expect(h.store.getSnapshot().job?.status).toBe("succeeded");
    expect(h.store.getSnapshot().problem).toBeNull();
  });

  test("the quota answer says why, holds the button and lifts after Retry-After", async () => {
    const h = harness({
      create: () =>
        new Response(
          JSON.stringify({ error: { code: "rate_limited", message: "Slow", requestId: "r" } }),
          { status: 429, headers: { "Content-Type": "application/json", "Retry-After": "30" } },
        ),
    });
    await h.store.start(3);
    expect(h.store.getSnapshot().problem).toEqual({ kind: "quota", until: NOW + 30_000 });
    const html = h.html();
    expect(html).toContain("Export limit reached");
    expect(html).toContain("Try again in 30 s.");
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Export v3/);
    expect(h.timers.map((t) => t.ms)).toEqual([30_000]);
    await h.tick();
    expect(h.store.getSnapshot().problem).toBeNull();
  });

  test("a failed job explains itself with its reason and attempts, and offers no file", async () => {
    const h = harness({
      polls: [
        job({
          status: "failed",
          attempts: 3,
          retryAfterMs: null,
          error: {
            code: "internal",
            message: "Internal error.",
            requestId: "r",
            details: { code: "encode_failed" },
          },
        }),
      ],
    });
    const off = h.store.attach();
    await h.store.start(3);
    await h.tick();
    off();
    const html = h.html();
    expect(html).toContain("The MP4 of v3 failed.");
    expect(html).toContain("The file couldn&#x27;t be made on our side.");
    expect(html).toContain("encode_failed");
    expect(html).toContain("3 attempts");
    expect(html).not.toContain("Download MP4");
    h.store.clear();
    expect(h.storage.data.has(`rantai.motion-export:${PRISM}`)).toBe(false);
    expect(h.html()).toContain("Export v3");
  });

  test("an isolated renderer that is down says Unavailable, try later", async () => {
    const h = harness({
      polls: [
        job({
          status: "failed",
          retryAfterMs: null,
          error: {
            code: "sandbox_unavailable",
            message: "x",
            requestId: "r",
            details: { code: "sandbox_unavailable" },
          },
        }),
      ],
    });
    const off = h.store.attach();
    await h.store.start(3);
    await h.tick();
    off();
    expect(h.html()).toContain("Unavailable, try later.");
  });

  test("an expired file can't be downloaded and a gone one is reported", async () => {
    const h = harness({
      polls: [
        job({ status: "succeeded", retryAfterMs: null, expiresAt: "2026-12-16T08:00:00.000Z" }),
      ],
    });
    await h.store.start(3);
    await h.store.cancel();
    expect(h.html()).toContain("This MP4 expired");
    expect(h.html()).not.toContain("Download MP4");
    const gone = harness({
      polls: [job({ status: "succeeded", retryAfterMs: null })],
      download: () => errorEnvelope(404, "not_found", "Not found"),
    });
    const off = gone.store.attach();
    await gone.store.start(3);
    await gone.tick();
    off();
    await gone.store.download();
    expect(gone.saved).toEqual([]);
    expect(gone.html()).toContain("This file is no longer available. Export again.");
  });

  test("a reload resumes the job from its id; a background tab polls less often", async () => {
    const storage = memoryStorage();
    storage.data.set(`rantai.motion-export:${PRISM}`, JOB);
    const h = harness(
      { polls: [job({ status: "running", stage: "rendering", completedFrames: 90 })] },
      storage,
    );
    h.hide();
    const off = h.store.attach();
    for (let i = 0; i < 4; i++) await new Promise((r) => setTimeout(r, 0));
    expect(h.store.getSnapshot().job?.completedFrames).toBe(90);
    expect(h.timers.map((t) => t.ms)).toEqual([4000]);
    off();
    expect(h.timers).toHaveLength(0);
  });

  test("progress is whole rendered frames", () => {
    expect(percentOf(job({ completedFrames: 359 }))).toBe(99);
    expect(percentOf(job({ frameCount: 0 }))).toBe(0);
  });
});
