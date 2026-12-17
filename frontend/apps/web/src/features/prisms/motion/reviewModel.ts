// Pure views over motion review threads: what each root shows on the version on screen, the pins
// the player draws, and the review decisions a person can download as JSON.

import type { PrismCommentDto, PrismVersionDto } from "@rantai/api-client";
import { type CommentThread, groupCommentThreads } from "../prismComments";
import {
  type MappingState,
  type MotionAnchor,
  type Placement,
  placementOn,
  rangeLabel,
  readMotionAnchor,
  targetLabel,
} from "./anchor";
import { type EngineState, type SceneCheck, savedScene } from "./engine";
import type { MotionScene } from "./scene";
import { checkSavedVersion } from "./versionIdentity";

export type ThreadFilter = "open" | "resolved" | "all";

export interface MotionThreadView {
  thread: CommentThread;
  root: PrismCommentDto;
  /** The anchor as posted, on the root's own version; null when it is unreadable. */
  original: MotionAnchor | null;
  /** Its place on the version on screen. */
  placement: Placement;
  /** Time-sorted number among the roots placed on the version on screen; 0 when not placed. */
  index: number;
  time: string;
  target: string;
  /** Unseen replies, edits or status changes since this browser last opened it. */
  fresh: boolean;
  /** The root's own version is gone or no longer plays, so its frame can't be shown. */
  originalUnavailable: boolean;
}

/**
 * Each version's scene as the engine judged it. Nothing while it loads; without it, the saved body
 * for timing only, so whole-frame comments keep working (spec §4).
 */
export function scenesByVersion(
  versions: readonly PrismVersionDto[],
  engine: EngineState,
): Map<number, SceneCheck> {
  const map = new Map<number, SceneCheck>();
  if (engine.status === "loading") return map;
  for (const v of versions) {
    const body = v.bodyContent ?? "";
    if (engine.status === "ready") {
      if (!checkSavedVersion(v, engine).ok) {
        const scene = savedScene(body);
        map.set(
          v.version,
          scene ? { ok: true, scene } : { ok: false, code: "invalid_json", path: "" },
        );
      } else {
        map.set(v.version, engine.check(body));
      }
    } else {
      const scene = savedScene(body);
      map.set(
        v.version,
        scene ? { ok: true, scene } : { ok: false, code: "invalid_json", path: "" },
      );
    }
  }
  return map;
}

export function sceneOf(scenes: Map<number, SceneCheck>, version: number): MotionScene | null {
  const parsed = scenes.get(version);
  return parsed?.ok ? parsed.scene : null;
}

/** Motion roots with their replies, sorted by time then creation (spec section 5). */
export function motionThreadViews(
  comments: readonly PrismCommentDto[],
  version: number,
  scenes: Map<number, SceneCheck>,
  seen: Readonly<Record<string, number>>,
): MotionThreadView[] {
  const views = groupCommentThreads(comments)
    .filter((t) => t.root.anchorKind === "motion")
    .map((thread): MotionThreadView => {
      const { root } = thread;
      const original = readMotionAnchor(root.anchor);
      const placement = placementOn(root, version);
      const shown = placement.anchor ?? original;
      const fps = sceneOf(scenes, root.version)?.fps ?? shown?.fps ?? 30;
      const originalScene = sceneOf(scenes, root.version);
      return {
        thread,
        root,
        original,
        placement,
        index: 0,
        time: shown ? rangeLabel(shown.startFrame, shown.endFrameExclusive, fps) : "",
        target: shown ? targetLabel(shown.target, sceneOf(scenes, version) ?? originalScene) : "",
        fresh: (seen[root.id] ?? -1) < (root.revision ?? 0),
        originalUnavailable: !original || !originalScene,
      };
    });
  views.sort((a, b) => {
    const at = (v: MotionThreadView) => (v.placement.anchor ?? v.original)?.startFrame ?? 0;
    return at(a) - at(b) || a.root.createdAt.localeCompare(b.root.createdAt);
  });
  let n = 0;
  for (const v of views) if (v.placement.anchor) v.index = ++n;
  return views;
}

/** Whether a thread shows under a filter on root status. */
export const shownBy = (filter: ThreadFilter, view: MotionThreadView) =>
  filter === "all" || (filter === "open") === (view.root.status === "open");

export function filterThreads(
  views: readonly MotionThreadView[],
  filter: ThreadFilter,
): MotionThreadView[] {
  return views.filter((v) => shownBy(filter, v));
}

/** What a pin needs: placed, open roots on this version (the active one even when resolved). */
export type PinAnchor = Pick<
  MotionAnchor,
  "sceneId" | "startFrame" | "endFrameExclusive" | "target"
>;

export interface ReviewPin {
  id: string;
  label: string;
  title: string;
  anchor: PinAnchor;
  draft?: boolean;
}

export function reviewPins(
  views: readonly MotionThreadView[],
  activeId: string | null,
): ReviewPin[] {
  const pins: ReviewPin[] = [];
  for (const v of views) {
    const anchor = v.placement.anchor;
    if (!anchor || (v.root.status !== "open" && v.root.id !== activeId)) continue;
    pins.push({
      id: v.root.id,
      label: String(v.index),
      title: `Comment ${v.index} at ${v.time}, ${v.target}: ${v.root.body.slice(0, 120)}`,
      anchor,
    });
  }
  return pins;
}

/** Counts per filter, for the drawer's tabs. */
export function filterCounts(views: readonly MotionThreadView[]) {
  const open = views.filter((v) => v.root.status === "open").length;
  return { open, resolved: views.length - open, all: views.length };
}

/** The roots that are not on this version for sure and need a person to look. */
export function needsReviewCount(views: readonly MotionThreadView[]): number {
  return views.filter((v) => v.root.status === "open" && v.placement.state === "needs_review")
    .length;
}

/** The review decisions of a Prism as a portable JSON document. */
export function reviewExport(input: {
  prismId: string;
  title: string;
  version: number;
  scene: MotionScene | null;
  views: readonly MotionThreadView[];
}): string {
  const placements = (root: PrismCommentDto) =>
    (root.placements ?? []).map((p) => ({
      version: p.version,
      mappingState: p.mappingState as MappingState,
      placementRevision: p.placementRevision,
      anchor: p.anchor,
    }));
  return JSON.stringify(
    {
      prismId: input.prismId,
      title: input.title,
      viewedVersion: input.version,
      fps: input.scene?.fps ?? null,
      durationFrames: input.scene?.durationFrames ?? null,
      frameRanges: "half-open [startFrame, endFrameExclusive)",
      threads: input.views.map((v) => ({
        id: v.root.id,
        version: v.root.version,
        author: v.root.authorLabel,
        createdAt: v.root.createdAt,
        status: v.root.status,
        resolvedInVersion: v.root.resolvedInVersion ?? null,
        body: v.root.body,
        anchor: v.root.anchor,
        placementOnViewedVersion: v.placement.state,
        placements: placements(v.root),
        replies: v.thread.replies.map((r) => ({
          id: r.id,
          author: r.authorLabel,
          createdAt: r.createdAt,
          body: r.body,
        })),
      })),
    },
    null,
    2,
  );
}
