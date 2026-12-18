// Pure rules for asking the agent to revise a film (spec §6): which threads may be selected and
// why not, the observed revisions sent with them, and plain-language views of what came back.

import type {
  MotionProposalDto,
  MotionProposalOutcomeDto,
  MotionProposalThreadRef,
} from "@rantai/api-client";
import { rangeLabel } from "./anchor";
import { type MotionThreadView, type ThreadFilter, shownBy } from "./reviewModel";
import type { MotionScene } from "./scene";

export const sameRefs = (
  a: readonly MotionProposalThreadRef[],
  b: readonly MotionProposalThreadRef[] | null,
) =>
  b !== null &&
  a.length === b.length &&
  a.every((r, i) => {
    const o = b[i];
    return (
      o !== undefined &&
      r.rootId === o.rootId &&
      r.threadRevision === o.threadRevision &&
      r.placementRevision === o.placementRevision
    );
  });

export const MAX_THREADS = 8;

export type ReviseScope = "target_in_scene" | "film";

/** The gated operations of §11.14; each needs its own explicit approval before a proposal. */
export interface Approvals {
  duration: boolean;
  assets: boolean;
  parent: boolean;
}

export const NO_APPROVALS: Approvals = { duration: false, assets: false, parent: false };

export interface SelectionContext {
  onLatest: boolean;
  chosen: ReadonlySet<string>;
  /** Shown under the drawer's current filter. */
  visible: boolean;
  /** A reply or re-pin on it is posting, failed, or typed and not posted. */
  unsettled: boolean;
}

/** Why a thread can't be checked right now, or null when it can. */
export function selectionBlock(view: MotionThreadView, ctx: SelectionContext): string | null {
  if (view.root.status !== "open") return "Resolved notes can't be sent";
  if (!ctx.visible) return "Hidden by the filter";
  if (!ctx.onLatest) return "Edits start from the latest version";
  const { placement } = view;
  if (!placement.anchor || placement.state === "needs_review")
    return "Re-pin it on this version first";
  if (placement.revision <= 0 || (view.root.revision ?? 0) <= 0)
    return "Refresh to include this note";
  if (ctx.unsettled) return "Post or discard its reply or re-pin first";
  if (!ctx.chosen.has(view.root.id) && ctx.chosen.size >= MAX_THREADS) {
    return `Up to ${MAX_THREADS} notes per request`;
  }
  return null;
}

/**
 * The roots a request may carry, in list order: live open roots on the latest version that the
 * current filter shows, placed, synced and with nothing of theirs pending, failed or unsaved. The
 * selection, its count, the confirmation and the outgoing body are all cut down to this set.
 */
export function eligibleRoots(
  views: readonly MotionThreadView[],
  ctx: { filter: ThreadFilter; onLatest: boolean; unsettled: ReadonlySet<string> },
): string[] {
  return views
    .filter((v) => {
      const id = v.root.id;
      return (
        selectionBlock(v, {
          onLatest: ctx.onLatest,
          chosen: new Set([id]),
          visible: shownBy(ctx.filter, v),
          unsettled: ctx.unsettled.has(id),
        }) === null
      );
    })
    .map((v) => v.root.id);
}

/** The revisions the person saw; the server refuses the request if either has moved since. */
export function threadRef(view: MotionThreadView): MotionProposalThreadRef {
  return {
    rootId: view.root.id,
    threadRevision: view.root.revision ?? 0,
    placementRevision: view.placement.revision,
  };
}

export type ProposalState =
  | "queued"
  | "generating"
  | "validating"
  | "ready"
  | "accepted"
  | "failed"
  | "needs_input"
  | "stale"
  | "discarded"
  | "expired";

const WORKING = new Set(["queued", "generating", "validating"]);
export const isWorking = (state: string) => WORKING.has(state);

export const PROGRESS_COPY: Record<string, string> = {
  queued: "Waiting for the agent…",
  generating: "The agent is writing edits…",
  validating: "Checking the edits against the film…",
};

/** Ended without a preview: what happened, in words that never suggest it worked. */
export const ENDED_COPY: Record<string, { title: string; body: string }> = {
  failed: {
    title: "The agent couldn't make a valid edit",
    body: "Nothing changed. Narrow the selection or add an instruction, then ask again.",
  },
  needs_input: {
    title: "The agent needs a decision first",
    body: "Some notes ask for different things. Answer in the threads, then ask again.",
  },
  stale: {
    title: "The film or a note changed",
    body: "This preview is out of date. Ask again from the current version.",
  },
  expired: {
    title: "This preview expired",
    body: "Previews last 24 hours. Ask again to get a fresh one.",
  },
  discarded: { title: "Preview discarded", body: "The film is unchanged." },
};

/**
 * Per-note results worth showing on a proposal that ended without a preview. Only "needs input"
 * has any: a failed, stale or expired run changed nothing, so no note was addressed by it.
 */
export function endedOutcomes(p: { state: string; outcomes: readonly MotionProposalOutcomeDto[] }) {
  return p.state === "needs_input" ? p.outcomes.filter((o) => o.result !== "addressed") : [];
}

export const OUTCOME_LABELS: Record<string, string> = {
  addressed: "Addressed",
  clarify: "Needs an answer",
  conflict: "Conflicts",
  unsupported: "Not possible",
};

const PROPERTY_LABELS: Record<string, string> = {
  translateX: "Horizontal position",
  translateY: "Vertical position",
  scaleX: "Width scale",
  scaleY: "Height scale",
  rotation: "Rotation",
  opacity: "Opacity",
  blur: "Blur",
  "style.font": "Font",
  "style.size": "Text size",
  "style.weight": "Weight",
  "style.fill": "Text color",
  "style.align": "Alignment",
  "style.lineHeight": "Line height",
  "style.letterSpacing": "Letter spacing",
  "style.wrapWidth": "Wrap width",
  "style.maxLines": "Line limit",
  fill: "Fill",
  stroke: "Stroke",
  radius: "Corner radius",
  fit: "Image fit",
  crop: "Crop",
  blend: "Blend",
  shadow: "Shadow",
  clip: "Clip",
};

export const propertyLabel = (p: string) => PROPERTY_LABELS[p] ?? p;

const OP_LABELS: Record<string, string> = {
  replaceText: "Text",
  replaceKeys: "Animation",
  setStyle: "Style",
  replaceUnitKeys: "Text animation",
  setTextAnimation: "Text animation",
  setMask: "Mask",
  setTransition: "Transition",
  setParent: "Group",
  replaceApprovedAsset: "Image",
  setShotDuration: "Shot length",
};

export interface ChangeView {
  key: string;
  what: string;
  where: string;
  when: string;
  rootIds: string[];
}

const str = (v: unknown) => (typeof v === "string" ? v : "");

function layerName(scene: MotionScene | null, layerId: string): string {
  for (const shot of scene?.scenes ?? []) {
    const layer = shot.layers.find((l) => l.id === layerId);
    if (layer) return layer.name.trim() || layer.id;
  }
  return layerId;
}

function framesOf(v: unknown): [number, number][] {
  if (!Array.isArray(v)) return [];
  return v.filter(
    (p): p is [number, number] =>
      Array.isArray(p) && p.length === 2 && p.every((n) => Number.isSafeInteger(n)),
  );
}

/** One line per validated operation: what changes, on which layer or shot, over which frames. */
export function changeViews(proposal: MotionProposalDto, scene: MotionScene | null): ChangeView[] {
  const fps = scene?.fps ?? 30;
  return proposal.operations.map((raw, i) => {
    const op = (raw ?? {}) as Record<string, unknown>;
    const name = str(op.op);
    const property = str(op.property);
    const layerId = str(op.layerId);
    const sceneId = str(op.sceneId);
    const shot = scene?.scenes.find((s) => s.id === sceneId)?.name ?? sceneId;
    const what =
      name === "replaceKeys" || name === "setStyle"
        ? propertyLabel(property)
        : (OP_LABELS[name] ?? name);
    const where = layerId ? `${layerName(scene, layerId)} · ${shot}` : shot;
    const when = framesOf(op.affectedFrames)
      .map(([a, b]) => rangeLabel(a, b, fps))
      .join(", ");
    const rootIds = Array.isArray(op.rootIds)
      ? op.rootIds.filter((r) => typeof r === "string")
      : [];
    return { key: `${i}`, what, where, when, rootIds };
  });
}

/** Film frames any operation touches, merged, for the comparison timeline. */
export function affectedFrames(proposal: MotionProposalDto): [number, number][] {
  const spans = proposal.operations
    .flatMap((raw) => framesOf((raw as Record<string, unknown> | null)?.affectedFrames))
    .sort((a, b) => a[0] - b[0]);
  const merged: [number, number][] = [];
  for (const [a, b] of spans) {
    const last = merged.at(-1);
    if (last && a <= last[1]) last[1] = Math.max(last[1], b);
    else merged.push([a, b]);
  }
  return merged;
}

/** Layer ids the proposal changes, from the server's derived scope. */
export function affectedLayers(proposal: MotionProposalDto): string[] {
  const scope = proposal.affectedScope as { layers?: unknown } | null;
  return Array.isArray(scope?.layers) ? scope.layers.filter((l) => typeof l === "string") : [];
}

/**
 * Shots the proposal gives a new length. `setShotDuration` keeps every key at its shot-local frame
 * (it adds or trims an end hold), so local time stays linked across it; no other length change is.
 */
export function declaredRetimes(proposal: Pick<MotionProposalDto, "operations">): string[] {
  const ids = new Set<string>();
  for (const raw of proposal.operations) {
    const op = (raw ?? {}) as Record<string, unknown>;
    if (op.op === "setShotDuration" && typeof op.sceneId === "string") ids.add(op.sceneId);
  }
  return [...ids];
}

/** "+1.0 s" or "−0.5 s"; empty when the film keeps its length. */
export function durationDelta(frames: number, fps: number): string {
  if (!frames) return "";
  const s = (Math.abs(frames) / fps).toFixed(1);
  return frames > 0 ? `+${s} s` : `−${s} s`;
}
