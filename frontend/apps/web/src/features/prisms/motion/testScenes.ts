// Test-only: schema-1 films and a review harness. The Sola fixture is schema 2, so review tests use
// this twelve-second stand-in: three 120-frame shots, a rotating can with a label, a slice, an end.

import type { PrismCommentDto, PrismVersionDto } from "@rantai/api-client";
import { diskEngine } from "@rantai/motion-engine/testing";
import { errorEnvelope, json, mockApi } from "../../../lib/testing";
import type { DraftStore } from "./composer";
import { type EngineState, readyEngine } from "./engine";
import type { MotionGeometry } from "./geometry";
import { type ReviewDeps, createReviewStore } from "./reviewStore";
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

export function versionOf(version: number, scene: MotionScene = reviewFilm()): PrismVersionDto {
  return {
    id: `v${version}`,
    version,
    bodyContent: JSON.stringify(scene),
    contentSha256: "",
    createdAt: "",
    manifestObjectKey: "",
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
    versions?: PrismVersionDto[];
    storage?: DraftStore;
    engine?: EngineState;
  } = {},
) {
  const versions = opts.versions ?? [versionOf(1)];
  const storage = opts.storage ?? memoryStorage();
  const server = { byKey: new Map<string, PrismCommentDto>(), failNext: 0, status: 503 };
  let n = 0;
  const { api, seen } = mockApi((req) => {
    if (req.method !== "POST") return errorEnvelope(404, "not_found", "x");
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
  };
  const deps = (): ReviewDeps => ({
    api,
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
  });
  const inputs = () => ({
    enabled: true,
    version: state.version,
    versions,
    comments: state.comments,
    activeId: state.activeId,
    canEdit: true,
    engine: opts.engine ?? testEngine(),
  });
  const store = createReviewStore(deps, inputs());
  const snap = () => {
    store.sync(inputs());
    return store.getSnapshot();
  };
  return { api, store, snap, seen, server, state, storage, versions };
}
