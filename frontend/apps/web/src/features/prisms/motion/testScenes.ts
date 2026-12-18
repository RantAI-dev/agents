// Test-only: schema-1 films and a review harness. The Sola fixture is schema 2, so review tests use
// this twelve-second stand-in: three 120-frame shots, a rotating can with a label, a slice, an end.

import type {
  MotionVersionIdentityDto,
  PrismCommentDto,
  PrismVersionDto,
  RantaiApi,
} from "@rantai/api-client";
import { diskEngine } from "@rantai/motion-engine/testing";
import { type SeenRequest, errorEnvelope, json, mockApi } from "../../../lib/testing";
import type { DraftStore } from "./composer";
import { type EngineState, readyEngine } from "./engine";
import type { MotionGeometry } from "./geometry";
import { type MotionReviewDeps, createMotionReviewStore } from "./motionReview";
import type { MotionLayer, MotionScene } from "./scene";

const rect = (
  id: string,
  name: string,
  z: number,
  box: [number, number, number, number],
  keys: MotionLayer["keys"] = {},
  span: [number, number] = [0, 120],
): MotionLayer => ({
  id,
  name,
  type: "shape",
  shape: "rect",
  fill: "#ff5611",
  z,
  inFrame: span[0],
  outFrameExclusive: span[1],
  box,
  keys,
});

/** 1920 × 1080, 30 fps, 360 frames: reveal [0,120), citrus [120,240), end [240,360). */
export function reviewFilm(): MotionScene {
  return {
    schema: 1,
    width: 1920,
    height: 1080,
    fps: 30,
    durationFrames: 360,
    background: "#ffc486",
    seed: 819,
    assets: [],
    scenes: [
      {
        id: "reveal",
        name: "Reveal",
        startFrame: 0,
        durationFrames: 120,
        layers: [
          rect("reveal_can", "Can", 2, [1240, 180, 300, 720], {
            rotation: [
              { frame: 0, value: -14, ease: "linear" },
              { frame: 119, value: 14, ease: "hold" },
            ],
            translateY: [
              { frame: 0, value: 40, ease: "outCubic" },
              { frame: 60, value: 0, ease: "hold" },
            ],
          }),
          rect("reveal_label", "Can label", 3, [1290, 420, 200, 240], {
            rotation: [
              { frame: 0, value: -14, ease: "linear" },
              { frame: 119, value: 14, ease: "hold" },
            ],
          }),
          {
            id: "reveal_headline",
            name: "Headline",
            type: "text",
            z: 1,
            inFrame: 0,
            outFrameExclusive: 120,
            box: [120, 320, 1040, 240],
            text: "Bright by nature.",
            style: { font: "brand-sans", size: 108, weight: 800, fill: "#952311" },
          },
          rect("reveal_hidden", "Ghost", 4, [0, 0, 200, 200], {
            opacity: [{ frame: 0, value: 0, ease: "hold" }],
          }),
        ],
      },
      {
        id: "citrus",
        name: "Citrus",
        startFrame: 120,
        durationFrames: 120,
        layers: [
          {
            id: "citrus_slice",
            name: "Slice",
            type: "shape",
            shape: "ellipse",
            fill: "#e93f19",
            z: 1,
            inFrame: 0,
            outFrameExclusive: 120,
            box: [100, 400, 300, 300],
            keys: {
              translateX: [
                { frame: 0, value: 0, ease: "linear" },
                { frame: 119, value: 1400, ease: "hold" },
              ],
              rotation: [
                { frame: 0, value: 0, ease: "linear" },
                { frame: 119, value: 360, ease: "hold" },
              ],
            },
          },
          rect("citrus_can", "Can", 2, [900, 200, 280, 680], {}, [30, 120]),
        ],
      },
      {
        id: "end",
        name: "End card",
        startFrame: 240,
        durationFrames: 120,
        layers: [rect("end_logo", "Logo", 1, [760, 400, 400, 280])],
      },
    ],
  };
}

export const PRISM_ID = "0193b5c2-0000-7000-8000-0000000000f1";

export function readyIdentity(
  version: number,
  overrides: Partial<MotionVersionIdentityDto> = {},
): MotionVersionIdentityDto {
  const engine = testEngine();
  return {
    version,
    state: "ready",
    engineFingerprint: engine.engineFingerprint,
    fontManifestHash: engine.fontManifestHash,
    sourceSha256: "a".repeat(64),
    mediaManifestSha256: "b".repeat(64),
    designRevision: "design-none",
    buildKey: "c".repeat(64),
    posterSha256: "d".repeat(64),
    proofAvailable: true,
    legacyRecovered: false,
    errorCode: null,
    ...overrides,
  };
}

export function versionOf(version: number, scene: MotionScene = reviewFilm()): PrismVersionDto {
  const motionIdentity = readyIdentity(version);
  return {
    id: `v${version}`,
    version,
    bodyContent: JSON.stringify(scene),
    contentSha256: motionIdentity.sourceSha256,
    createdAt: "",
    manifestObjectKey: "",
    motionIdentity,
  };
}

/** Local storage in memory, so a "refresh" is a second store over the same map. */
export function memoryStorage(): DraftStore & { data: Map<string, string> } {
  const data = new Map<string, string>();
  return {
    data,
    getItem: (k) => data.get(k) ?? null,
    setItem: (k, v) => {
      data.set(k, v);
    },
    removeItem: (k) => {
      data.delete(k);
    },
  };
}

let engine: EngineState | null = null;

/** The committed WebAssembly engine with the packaged fonts, loaded from disk once per process. */
export function testEngine(): Extract<EngineState, { status: "ready" }> {
  engine ??= readyEngine(diskEngine().fonts);
  return engine as Extract<EngineState, { status: "ready" }>;
}

/** Engine geometry for a scene, as the review store builds it. */
export const testGeometry = (scene: MotionScene): MotionGeometry => testEngine().geometryOf(scene);

/**
 * A review store over a scripted comments server. The server keeps one comment per
 * `Idempotency-Key` and replays it, like the backend; `failNext` makes the next post fail.
 */
export function reviewHarness(
  opts: {
    version?: number;
    sendToChat?: MotionReviewDeps["sendToChat"];
    versions?: PrismVersionDto[];
    storage?: DraftStore;
    engine?: EngineState;
    /** Answers any request it recognises first; the rest falls through to comment posting. */
    route?: (req: SeenRequest) => Response | Promise<Response> | null;
    /** False for a reviewer who may only comment (no revise or inspector). */
    canEdit?: boolean;
    /** The API the store sees, e.g. one routed through an invite token. */
    wrapApi?: (api: RantaiApi) => RantaiApi;
  } = {},
) {
  const versions = opts.versions ?? [versionOf(1)];
  const storage = opts.storage ?? memoryStorage();
  const server = { byKey: new Map<string, PrismCommentDto>(), failNext: 0, status: 503 };
  let n = 0;
  const { api, seen } = mockApi((req) => {
    const routed = opts.route?.(req);
    if (routed) return routed;
    if (req.method !== "POST" || !req.path.endsWith("/comments")) {
      return errorEnvelope(404, "not_found", "x");
    }
    if (server.failNext > 0) {
      server.failNext -= 1;
      return errorEnvelope(server.status, "internal", "Try again");
    }
    const key = req.headers.get("Idempotency-Key") ?? "";
    const known = server.byKey.get(key);
    if (known) return json(known, 201);
    const body = req.body as Record<string, unknown>;
    n += 1;
    const comment: PrismCommentDto = {
      id: `c${n}`,
      prismId: PRISM_ID,
      parentId: (body.parentId as string | undefined) ?? null,
      version: body.version as number,
      anchorKind: (body.anchorKind as string | undefined) ?? "motion",
      anchor: body.anchor ?? {},
      body: body.body as string,
      authorLabel: "Maya Chen",
      authorUserId: "u1",
      status: "open",
      createdAt: `2026-12-16T10:00:0${n}.000Z`,
      revision: 0,
      placements: [],
    };
    server.byKey.set(key, comment);
    return json(comment, 201);
  });
  const state = {
    comments: [] as PrismCommentDto[],
    activeId: null as string | null,
    version: opts.version ?? 1,
    notices: [] as string[],
    revealed: 0,
    showLatest: 0,
    saved: [] as number[],
    /** Timers the store scheduled, run by the test with `tick()`. */
    timers: [] as { run: () => void; ms: number }[],
  };
  const storeApi = opts.wrapApi ? opts.wrapApi(api) : api;
  const deps = (): MotionReviewDeps => ({
    sendToChat: opts.sendToChat,
    api: storeApi,
    prismId: PRISM_ID,
    storage,
    announce: (m) => state.notices.push(m),
    reveal: () => {
      state.revealed += 1;
    },
    selectVersion: (v) => {
      state.version = v;
    },
    accept: (c) => {
      state.comments = state.comments.some((x) => x.id === c.id)
        ? state.comments.map((x) => (x.id === c.id ? c : x))
        : [...state.comments, c];
    },
    reload: async () => undefined,
    setActiveId: (id) => {
      state.activeId = id;
    },
    setStatus: async (id, status) => {
      state.comments = state.comments.map((c) => (c.id === id ? { ...c, status } : c));
    },
    showLatest: () => {
      state.showLatest += 1;
    },
    saved: (v) => {
      state.saved.push(v.version);
    },
    schedule: (run, ms) => {
      const timer = { run, ms };
      state.timers.push(timer);
      return () => {
        state.timers = state.timers.filter((t) => t !== timer);
      };
    },
  });
  const inputs = () => ({
    enabled: true,
    version: state.version,
    versions,
    comments: state.comments,
    activeId: state.activeId,
    canEdit: opts.canEdit ?? true,
    engine: opts.engine ?? testEngine(),
  });
  const store = createMotionReviewStore(deps, inputs());
  const snap = () => {
    store.sync(inputs());
    return store.getSnapshot();
  };
  /** Runs the timers due now and lets their requests settle. */
  const tick = async () => {
    const due = state.timers;
    state.timers = [];
    for (const t of due) t.run();
    await settle();
  };
  return { api, store, snap, tick, seen, server, state, storage, versions };
}

/** Lets pending fetches and their promise chains finish. */
export async function settle() {
  for (let i = 0; i < 6; i++) await new Promise((r) => setTimeout(r, 0));
}

/** An open root pinned to a layer on `version`, with the revisions the server starts at. */
export function placedRoot(
  id: string,
  body: string,
  opts: { version?: number; layerId?: string; status?: string; frame?: number } = {},
): PrismCommentDto {
  const version = opts.version ?? 1;
  const frame = opts.frame ?? 60;
  const anchor = {
    schema: 1,
    sceneId: "reveal",
    startFrame: frame,
    endFrameExclusive: frame + 1,
    referenceFrame: frame,
    sceneOffsetFrames: frame,
    fps: 30,
    target: opts.layerId
      ? { type: "layer", layerId: opts.layerId, local: [0.5, 0.5], stage: [0.5, 0.5] }
      : { type: "frame" },
  };
  return {
    id,
    prismId: PRISM_ID,
    version,
    anchorKind: "motion",
    anchor,
    body,
    authorLabel: "Jon Bell",
    status: opts.status ?? "open",
    createdAt: "2026-12-16T09:00:00.000Z",
    revision: 1,
    placements: [
      {
        version,
        anchor,
        mappingState: "exact",
        placementRevision: 1,
        provenance: {},
        updatedAt: "2026-12-16T09:00:00.000Z",
      },
    ],
  };
}
