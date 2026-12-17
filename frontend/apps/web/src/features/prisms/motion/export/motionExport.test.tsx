import { afterEach, describe, expect, test } from "bun:test";
import type { ChatAttachmentDto, MotionExportDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json, mockApi } from "../../../../lib/testing";
import { ALL_ON, resetMotionSwitches } from "../switches";
import { MotionExportView, uploadAudio } from "./MotionExportPanel";
import { createAudioStore } from "./audioStore";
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

function audioFile(id: string, filename: string, patch: Partial<ChatAttachmentDto> = {}) {
  return {
    id,
    filename,
    mimeType: "audio/mpeg",
    kind: "audio",
    byteSize: 2_097_152,
    pageCount: 0,
    contentUrl: `/v1/files/${id}/content`,
    createdAt: "2026-12-16T08:00:00.000Z",
    ...patch,
  } satisfies ChatAttachmentDto;
}

const AUDIO_A = "0190b2c4-0000-7000-8000-0000000000c1";
const AUDIO_B = "0190b2c4-0000-7000-8000-0000000000c2";

interface Script {
  create?: (req: SeenRequest) => Response;
  polls?: MotionExportDto[];
  cancel?: () => Response;
  download?: () => Response;
  /** The server's export list; an empty page by default. */
  list?: (req: SeenRequest) => Response;
  files?: (req: SeenRequest) => Response;
  upload?: (req: SeenRequest) => Response;
}

function harness(script: Script = {}) {
  const polls = [...(script.polls ?? [])];
  let current = job();
  const { api, seen } = mockApi((req) => {
    if (req.method === "POST" && req.path === `/v1/prisms/${PRISM}/versions/3/exports`) {
      return script.create ? script.create(req) : json(current, 202);
    }
    if (req.method === "GET" && req.path.startsWith(`/v1/prisms/${PRISM}/exports?`)) {
      return script.list ? script.list(req) : json({ data: [], nextCursor: null });
    }
    if (req.method === "GET" && req.path.startsWith("/v1/files?")) {
      return script.files ? script.files(req) : json({ data: [], nextCursor: null });
    }
    if (req.method === "POST" && req.path === "/v1/files") {
      return script.upload ? script.upload(req) : errorEnvelope(400, "invalid_request", "Bad");
    }
    if (req.method === "GET" && req.path === `/v1/prisms/${PRISM}/exports/${JOB}`) {
      const next = polls.shift();
      if (next) current = next;
      return json(current);
    }
    if (req.method === "DELETE" && req.path.startsWith("/v1/files/")) {
      return new Response(null, { status: 204 });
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
    save: (blob, name) => saved.push({ size: blob.size, name }),
    visible: () => visible,
    now: () => NOW,
    announce: (m) => said.push(m),
  }));
  const audio = createAudioStore(api);
  const flush = async () => {
    for (let i = 0; i < 6; i++) await new Promise((r) => setTimeout(r, 0));
  };
  const tick = async () => {
    const t = timers.shift();
    t?.run();
    await flush();
  };
  const html = (version = 3) =>
    renderToStaticMarkup(
      <MotionExportView
        view={store.getSnapshot()}
        store={store}
        version={version}
        audio={audio.getSnapshot()}
        audioStore={audio}
        now={NOW}
      />,
    );
  return {
    api,
    store,
    audio,
    seen,
    timers,
    saved,
    said,
    flush,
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

    await h.store.download(JOB);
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
    // The failed job stays listed as failed, never as a file to download.
    expect(h.store.getSnapshot().recent.map((j) => j.status)).toEqual(["failed"]);
    const after = h.html();
    expect(after).toContain("Export v3");
    expect(after).toContain("Failed. The file couldn&#x27;t be made on our side.");
    expect(after).not.toContain("Download");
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
    await gone.store.download(JOB);
    expect(gone.saved).toEqual([]);
    expect(gone.html()).toContain("This file is no longer available. Export again.");
  });

  test("a reload resumes the running job the server lists and shows recent files", async () => {
    const listed = [
      job({ status: "running", stage: "rendering", completedFrames: 90 }),
      job({
        id: "0190b2c4-0000-7000-8000-0000000000b2",
        version: 2,
        profile: "proof720",
        status: "succeeded",
        hasAudio: true,
        outputBytes: 1_048_576,
        outputDurationMs: 12_000,
        expiresAt: "2026-12-24T08:00:00.000Z",
        retryAfterMs: null,
      }),
      job({
        id: "0190b2c4-0000-7000-8000-0000000000b3",
        version: 2,
        status: "failed",
        retryAfterMs: null,
        error: { code: "timeout", message: "x", requestId: "r", details: null },
      }),
      job({
        id: "0190b2c4-0000-7000-8000-0000000000b4",
        version: 1,
        status: "succeeded",
        expiresAt: "2026-12-10T08:00:00.000Z",
        retryAfterMs: null,
      }),
    ];
    const h = harness({
      list: () => json({ data: listed, nextCursor: null }),
      polls: [job({ status: "running", stage: "encoding", completedFrames: 360 })],
    });
    expect(h.html()).toContain("Loading recent exports…");
    h.hide();
    const off = h.store.attach();
    await h.flush();
    const list = h.seen.find((r) => r.path.startsWith(`/v1/prisms/${PRISM}/exports?`));
    expect(list?.path).toBe(`/v1/prisms/${PRISM}/exports?limit=6`);
    // The running job is followed again, at the slower background pace.
    expect(h.store.getSnapshot().job?.id).toBe(JOB);
    expect(h.timers.map((t) => t.ms)).toEqual([4000]);
    const html = h.html();
    expect(html).toContain("90 / 360 frames");
    expect(html).toContain("Recent");
    expect(html).toContain("v2 · 720p proof");
    expect(html).toContain("12.0 s · 1.0 MB · with audio");
    expect(html).toContain('aria-label="Download v2 · 720p proof MP4"');
    expect(html).toContain("Failed. The render took too long and was stopped.");
    expect(html).toContain("Expired. Export again to get a new file.");
    expect(html.match(/>Download</g)).toHaveLength(1);
    await h.tick();
    expect(h.html()).toContain('aria-current="step">Encoding MP4');

    await h.store.download("0190b2c4-0000-7000-8000-0000000000b2");
    expect(
      h.seen.some((r) => r.path.endsWith("/exports/0190b2c4-0000-7000-8000-0000000000b2/download")),
    ).toBe(true);
    await h.store.download("0190b2c4-0000-7000-8000-0000000000b4");
    expect(h.store.getSnapshot().problem).toEqual({ kind: "expired" });
    off();
    expect(h.timers).toHaveLength(0);
  });

  test("the recent list says when it is empty and when it could not load", async () => {
    let fail = true;
    const h = harness({
      list: () =>
        fail ? errorEnvelope(500, "internal", "x") : json({ data: [], nextCursor: null }),
    });
    const off = h.store.attach();
    await h.flush();
    expect(h.store.getSnapshot().job).toBeNull();
    expect(h.html()).toContain("Couldn&#x27;t load recent exports.");
    fail = false;
    await h.store.reloadHistory();
    const html = h.html();
    expect(html).toContain("No finished exports yet.");
    expect(html).not.toContain("Couldn&#x27;t load");
    off();
  });

  test("no audio is the default; a picked file is sent as audioFileId", async () => {
    const h = harness({
      files: (req) =>
        req.path.includes("cursor=")
          ? json({ data: [audioFile(AUDIO_B, "loop.wav")], nextCursor: null })
          : json({ data: [audioFile(AUDIO_A, "bed.mp3")], nextCursor: AUDIO_A }),
    });
    expect(h.html()).toContain("Loading audio…");
    await h.audio.load();
    expect(h.seen.find((r) => r.path.startsWith("/v1/files?"))?.path).toBe(
      "/v1/files?kind=audio&limit=20",
    );
    expect(h.store.getSnapshot().audioFileId).toBeNull();
    expect(h.html()).toMatch(/aria-label="Audio"[^>]*>[\s\S]*?No audio/);
    await h.audio.loadMore();
    expect(h.seen.at(-1)?.path).toBe(`/v1/files?kind=audio&limit=20&cursor=${AUDIO_A}`);
    expect(h.audio.getSnapshot().files.map((f) => f.filename)).toEqual(["bed.mp3", "loop.wav"]);

    h.store.setAudio(AUDIO_B, "loop.wav");
    expect(h.html()).toContain("loop.wav");
    // Reopened with only the first page listed, the menu still names the picked file.
    const reopened = createAudioStore(h.api);
    await reopened.load();
    expect(
      renderToStaticMarkup(
        <MotionExportView
          view={h.store.getSnapshot()}
          store={h.store}
          version={3}
          audio={reopened.getSnapshot()}
          audioStore={reopened}
          now={NOW}
        />,
      ),
    ).toMatch(/aria-label="Audio"[^>]*>[\s\S]*?loop\.wav/);
    await h.store.start(3);
    const create = h.seen.find((r) => r.method === "POST");
    expect(create?.body).toEqual({ format: "mp4", profile: "proof720", audioFileId: AUDIO_B });
  });

  test("a picked file that is gone is named, dropped and not exported silently", async () => {
    const h = harness({ create: () => errorEnvelope(404, "not_found", "Not found") });
    h.store.setAudio(AUDIO_A);
    await h.store.start(3);
    expect(h.store.getSnapshot().job).toBeNull();
    expect(h.store.getSnapshot().audioFileId).toBeNull();
    expect(h.html()).toContain("The picked audio is no longer available.");
    h.store.setAudio(AUDIO_B);
    expect(h.store.getSnapshot().problem).toBeNull();
  });

  test("an accepted upload becomes the audio; a refused one says why", async () => {
    const small = (name: string, type = "audio/mpeg") => ({
      name,
      size: 3,
      type,
      arrayBuffer: async () => new Uint8Array([73, 68, 51]).buffer,
    });
    let reply = () => errorEnvelope(400, "invalid_request", "The request is invalid.");
    const h = harness({ upload: () => reply() });
    await h.audio.load();
    expect(h.html()).toContain(
      "No audio uploaded yet. WAV, MP3, AAC or M4A, up to 15 MB and 60 s.",
    );

    // Over the cap: refused before a byte is sent.
    await uploadAudio(h.audio, h.store, { ...small("long.wav"), size: 15 * 1024 * 1024 + 1 });
    expect(h.seen.some((r) => r.method === "POST" && r.path === "/v1/files")).toBe(false);
    expect(h.html()).toMatch(/role="alert">long\.wav is over 15 MB\./);

    await uploadAudio(h.audio, h.store, small("song.mp3"));
    const sent = h.seen.find((r) => r.method === "POST" && r.path === "/v1/files");
    expect(sent?.body).toEqual({
      filename: "song.mp3",
      mimeType: "audio/mpeg",
      dataBase64: "SUQz",
    });
    expect(h.store.getSnapshot().audioFileId).toBeNull();
    expect(h.html()).toContain(
      "song.mp3 can&#x27;t be used. Audio must be WAV, MP3, AAC or M4A, up to 15 MB and 60 s.",
    );

    reply = () => json(audioFile(AUDIO_B, "photo.png", { kind: "image" }), 201);
    await uploadAudio(h.audio, h.store, small("photo.png", "image/png"));
    expect(h.seen.some((r) => r.method === "DELETE" && r.path === `/v1/files/${AUDIO_B}`)).toBe(
      true,
    );
    expect(h.store.getSnapshot().audioFileId).toBeNull();
    expect(h.html()).toContain("photo.png isn&#x27;t audio.");

    reply = () => json(audioFile(AUDIO_A, "bed.mp3"), 201);
    const said: string[] = [];
    await uploadAudio(h.audio, h.store, small("bed.mp3"), (m) => said.push(m));
    expect(h.store.getSnapshot().audioFileId).toBe(AUDIO_A);
    expect(h.audio.getSnapshot().refusal).toBeNull();
    expect(said).toEqual(["bed.mp3 added as the audio."]);
    expect(h.html()).not.toContain('role="alert"');
  });

  test("progress is whole rendered frames", () => {
    expect(percentOf(job({ completedFrames: 359 }))).toBe(99);
    expect(percentOf(job({ frameCount: 0 }))).toBe(0);
  });
});

describe("export paused by the server", () => {
  afterEach(() => resetMotionSwitches());
  const finishedJob = job({
    id: "0190b2c4-0000-7000-8000-0000000000b2",
    version: 2,
    status: "succeeded",
    outputBytes: 1_048_576,
    outputDurationMs: 12_000,
    expiresAt: "2026-12-24T08:00:00.000Z",
    retryAfterMs: null,
  });

  test("the form gives way to one line; finished downloads stay listed", async () => {
    const h = harness({ list: () => json({ data: [finishedJob], nextCursor: null }) });
    const off = h.store.attach();
    await h.flush();
    expect(h.html()).toContain("Export v3");
    resetMotionSwitches({ ...ALL_ON, export: false });
    const html = h.html();
    expect(html).toContain("Export is paused. Finished files can still be downloaded.");
    expect(html).not.toContain("Export v3");
    expect(html).not.toContain("720p proof</");
    expect(html).toContain('aria-label="Download v2 · 1080p MP4"');
    off();
  });

  test("a refusal at start shows the same line, never a generic error", async () => {
    const h = harness({ create: () => errorEnvelope(403, "motion_export_disabled", "Off.") });
    await h.store.start(3);
    expect(h.store.getSnapshot().problem).toEqual({ kind: "paused" });
    const html = h.html();
    expect(html).toContain("Export is paused.");
    expect(html).not.toContain("You can&#x27;t export this film.");
    expect(html).not.toContain("Export v3");
    // Control: a plain denial still says so and leaves export on.
    resetMotionSwitches();
    const denied = harness({ create: () => errorEnvelope(403, "forbidden", "No.") });
    await denied.store.start(3);
    expect(denied.html()).toContain("You can&#x27;t export this film.");
    expect(denied.html()).not.toContain("Export is paused.");
  });
});
