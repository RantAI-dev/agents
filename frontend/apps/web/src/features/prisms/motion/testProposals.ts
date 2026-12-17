// Test-only: a scripted proposal server for the revise and compare tests. It answers the motion
// proposal routes and direct-override saves the way the backend contract does, so the stores are
// driven through the real API client.

import type { MotionProposalDto, PrismVersionDto } from "@rantai/api-client";
import { type SeenRequest, errorEnvelope, json } from "../../../lib/testing";
import type { VersionLineage } from "./compare";
import type { SceneCheck } from "./engine";
import type { CompareView } from "./reviseStore";
import type { MotionScene } from "./scene";
import { reviewFilm, testEngine, versionOf } from "./testScenes";

/** The candidate the agent returns: the headline reworded, nothing else. */
export function candidateFilm(): MotionScene {
  const film = reviewFilm();
  return {
    ...film,
    scenes: film.scenes.map((s) =>
      s.id !== "reveal"
        ? s
        : {
            ...s,
            layers: s.layers.map((l) =>
              l.id === "reveal_headline" && l.type === "text"
                ? { ...l, text: "Bright, naturally." }
                : l,
            ),
          },
    ),
  };
}

export function proposalOf(
  state: string,
  patch: Partial<MotionProposalDto> = {},
): MotionProposalDto {
  const ready = state === "ready" || state === "accepted";
  return {
    id: "pr1",
    baseVersion: 2,
    state,
    scope: "target_in_scene",
    allowDurationChange: false,
    allowAssetReplacement: false,
    allowReparenting: false,
    durationDeltaFrames: 0,
    threads: [{ rootId: "r1", threadRevision: 1, placementRevision: 1 }],
    operations: ready
      ? [
          {
            op: "replaceText",
            sceneId: "reveal",
            layerId: "reveal_headline",
            text: "Bright, naturally.",
            affectedFrames: [[0, 120]],
            rootIds: ["r1"],
          },
        ]
      : [],
    outcomes: ready
      ? [
          { rootId: "r1", result: "addressed", summary: "Reworded the headline." },
          { rootId: "r2", result: "clarify", summary: "Which blue? Two are in the brand kit." },
        ]
      : [],
    affectedScope: ready
      ? { scenes: ["reveal"], layers: ["reveal_headline"], frames: [[0, 120]], rootIds: ["r1"] }
      : {},
    candidateDigest: ready ? "sha256:abc" : null,
    candidateBody: ready ? JSON.stringify(candidateFilm()) : null,
    errorCode: null,
    diagnostics: [],
    acceptedVersion: null,
    expiresAt: "2026-12-17T10:00:00.000Z",
    retryAfterMs: ready ? null : 800,
    createdAt: "2026-12-16T10:00:00.000Z",
    updatedAt: "2026-12-16T10:00:00.000Z",
    ...patch,
  };
}

export interface ProposalScript {
  /** Answers to successive polls; the last one repeats. */
  polls: MotionProposalDto[];
  createError?: Response | null;
  acceptError?: Response | null;
  saveError?: Response | null;
  saved?: PrismVersionDto;
}

const PROPOSALS = /\/motion\/proposals(?:\/([^/]+))?(\/accept)?$/;

/** A `route` for `reviewHarness`: proposals, accept, discard and direct saves. */
export function proposalRoute(script: ProposalScript) {
  let polled = 0;
  return (req: SeenRequest): Response | null => {
    if (req.method === "POST" && req.path.endsWith("/versions")) {
      if (script.saveError) return script.saveError;
      return json(script.saved ?? versionOf(3, candidateFilm()), 201);
    }
    const m = PROPOSALS.exec(req.path);
    if (!m) return null;
    const [, id, accept] = m;
    if (req.method === "POST" && !id) {
      if (!req.headers.get("Idempotency-Key")) return errorEnvelope(400, "invalid_request", "x");
      if (script.createError) return script.createError;
      return json({ id: "pr1", state: "queued", retryAfterMs: 800 }, 202);
    }
    if (req.method === "GET" && id) {
      const next = script.polls[Math.min(polled, script.polls.length - 1)];
      polled += 1;
      return next ? json(next) : errorEnvelope(404, "not_found", "x");
    }
    if (req.method === "POST" && accept) {
      if (script.acceptError) return script.acceptError;
      return json(script.saved ?? versionOf(3, candidateFilm()), 201);
    }
    if (req.method === "DELETE" && id) return new Response(null, { status: 204 });
    return null;
  };
}

/** The server-shaped identity lineage between two cuts in tests (production reads it from the API). */
export function testLineage(
  before: MotionScene,
  after: MotionScene,
  fromVersion: number,
  toVersion: number,
): VersionLineage {
  const interval = (scene: MotionScene, id: string) => {
    const shot = scene.scenes.find((s) => s.id === id);
    return shot
      ? ([shot.startFrame, shot.startFrame + shot.durationFrames] as [number, number])
      : null;
  };
  const shots: VersionLineage["shots"][number][] = [];
  const tombstones: VersionLineage["tombstones"][number][] = [];
  for (const shot of before.scenes) {
    const old = interval(before, shot.id);
    const next = interval(after, shot.id);
    if (!old) continue;
    if (!next) {
      tombstones.push({ shotId: shot.id, old });
      continue;
    }
    const retimed = old[1] - old[0] !== next[1] - next[0];
    shots.push({
      shotId: shot.id,
      old,
      new: next,
      retimed,
      retimedBySetShotDuration: retimed,
    });
  }
  return { schema: 1, fromVersion, toVersion, shots, tombstones };
}

/** The comparison of the base film and the candidate, changed over frames 30–90. */
export function compareView(
  after: SceneCheck = testEngine().check(JSON.stringify(candidateFilm())),
): CompareView {
  const before = reviewFilm();
  const afterScene = after.ok ? after.scene : before;
  return {
    proposalId: "pr1",
    slotEpoch: 1,
    baseVersion: 2,
    nextVersion: 3,
    candidateDigest: "sha256:abc",
    lineage: testLineage(before, afterScene, 2, 3),
    before,
    after,
    frames: [[30, 90]],
    layers: ["reveal_headline"],
  };
}
