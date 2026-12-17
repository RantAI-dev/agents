// The motion composer's model (spec section 4, steps 5–6): a frozen location, an optional range in
// the same shot, text, and one client key that every retry reuses as the `Idempotency-Key`.
// Drafts are kept in local storage so a refresh or a dismissed composer never loses them.

import { ApiRequestError, type PrismCommentDto, type RantaiApi } from "@rantai/api-client";
import {
  type FrameRange,
  type MotionAnchor,
  type RangeProblem,
  buildMotionAnchor,
  rangeProblem,
  splitAtCut,
} from "./anchor";
import type { MotionGeometry } from "./geometry";
import { FRAME_CHOICE, type TargetChoice, targetStage } from "./pins";
import { type MotionScene, shotAt } from "./scene";
import { PAUSED_COPY, pausedBy } from "./switches";
import { motionTelemetry, nowMs } from "./telemetry";

export interface MotionDraft {
  /** Sent as `Idempotency-Key`: made once, reused by every retry of this draft. */
  key: string;
  prismId: string;
  /** The version the location was picked on; posting never moves it to another one. */
  version: number;
  buildKey: string;
  range: FrameRange;
  choices: TargetChoice[];
  choiceId: string;
  text: string;
  /** A proof-origin draft: permanently frame-only across proof loss, refresh and retry. */
  frameOnly: boolean;
  /** Re-pinning a root on `version` instead of starting a thread. */
  repin: { rootId: string; expectedRevision: number } | null;
}

export type DraftStatus =
  | { kind: "editing" }
  | { kind: "sending" }
  | { kind: "failed"; message: string; retry: boolean };

export function newKey(): string {
  const c = globalThis.crypto;
  if (c && typeof c.randomUUID === "function") return c.randomUUID();
  return `k-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

export function newDraft(init: {
  prismId: string;
  version: number;
  buildKey: string;
  frame: number;
  choices: readonly TargetChoice[];
  frameOnly?: boolean;
  repin?: MotionDraft["repin"];
  key?: string;
}): MotionDraft {
  const frameOnly = init.frameOnly === true;
  const choices = frameOnly
    ? [FRAME_CHOICE]
    : init.choices.length > 0
      ? [...init.choices]
      : [FRAME_CHOICE];
  return {
    key: init.key ?? newKey(),
    prismId: init.prismId,
    version: init.version,
    buildKey: init.buildKey,
    range: { start: init.frame, endExclusive: init.frame + 1, reference: init.frame },
    choices,
    choiceId: frameOnly ? FRAME_CHOICE.id : (choices[0] as TargetChoice).id,
    text: "",
    frameOnly,
    repin: init.repin ?? null,
  };
}

/** A frame-only draft can never carry a wider range or a geometry target. */
export function frameOnlyDraft(d: MotionDraft): MotionDraft {
  if (!d.frameOnly) return d;
  const reference = d.range.reference;
  const same =
    d.range.start === reference &&
    d.range.endExclusive === reference + 1 &&
    d.choices.length === 1 &&
    d.choices[0]?.id === FRAME_CHOICE.id &&
    d.choiceId === FRAME_CHOICE.id;
  return same
    ? d
    : {
        ...d,
        range: { start: reference, endExclusive: reference + 1, reference },
        choices: [FRAME_CHOICE],
        choiceId: FRAME_CHOICE.id,
      };
}

/** A changed intent (text, target, range) gets a fresh key; an unchanged retry keeps it. */
export function withChangedKey(before: MotionDraft, after: MotionDraft): MotionDraft {
  if (
    before.text === after.text &&
    before.choiceId === after.choiceId &&
    before.range.start === after.range.start &&
    before.range.endExclusive === after.range.endExclusive &&
    before.range.reference === after.range.reference &&
    before.version === after.version &&
    before.prismId === after.prismId &&
    before.repin?.rootId === after.repin?.rootId &&
    before.repin?.expectedRevision === after.repin?.expectedRevision
  ) {
    return after;
  }
  return { ...after, key: newKey() };
}

export function draftChoice(d: MotionDraft): TargetChoice {
  return d.choices.find((c) => c.id === d.choiceId) ?? FRAME_CHOICE;
}

export const hasRange = (d: MotionDraft) => d.range.endExclusive > d.range.start + 1;

/** The end of the shot the pinned frame is in: a range can end on this cut, not past it. */
export function shotEnd(scene: MotionScene, frame: number): number {
  const shot = shotAt(scene, frame);
  return shot ? shot.startFrame + shot.durationFrames : scene.durationFrames;
}

/** Turns the range on (1.5 s or up to the cut) or back to the one pinned frame. */
export function withRange(scene: MotionScene, d: MotionDraft, on: boolean): MotionDraft {
  if (d.frameOnly) return d;
  const { reference } = d.range;
  const endExclusive = on
    ? Math.min(reference + Math.round(scene.fps * 1.5), shotEnd(scene, reference))
    : reference + 1;
  return { ...d, range: { start: reference, endExclusive, reference } };
}

export function withBounds(d: MotionDraft, start: number, endExclusive: number): MotionDraft {
  return { ...d, range: { ...d.range, start, endExclusive } };
}

/** I: the range starts on `frame`; it must not start after the pinned frame. */
export function markIn(d: MotionDraft, frame: number): MotionDraft | null {
  if (frame > d.range.reference) return null;
  const end = Math.max(d.range.endExclusive, d.range.reference + 1);
  return withBounds(d, frame, end);
}

/** O: the range ends after `frame`; it must not end before the pinned frame. */
export function markOut(d: MotionDraft, frame: number): MotionDraft | null {
  if (frame < d.range.reference) return null;
  return withBounds(d, Math.min(d.range.start, d.range.reference), frame + 1);
}

export type DraftCheck =
  | { ok: true; anchor: MotionAnchor }
  | { ok: false; problem: RangeProblem | { reason: "target" } | { reason: "empty" } };

/** The anchor to post, built on the draft's own version: never on the frame shown at Post. */
export function checkDraft(
  scene: MotionScene,
  geometry: MotionGeometry,
  input: MotionDraft,
): DraftCheck {
  const d = frameOnlyDraft(input);
  const problem = rangeProblem(scene, d.range);
  if (problem) return { ok: false, problem };
  if (!d.repin && !d.text.trim()) return { ok: false, problem: { reason: "empty" } };
  const target = targetStage(geometry, draftChoice(d).target, d.range);
  const anchor = target && buildMotionAnchor(scene, d.range, target);
  return anchor ? { ok: true, anchor } : { ok: false, problem: { reason: "target" } };
}

/** "Split into two comments" on a cut: the pinned part, then a whole-frame note after the cut. */
export function splitDraft(scene: MotionScene, d: MotionDraft): [MotionDraft, MotionDraft] | null {
  const halves = splitAtCut(scene, d.range);
  if (!halves) return null;
  const [first, second] = halves;
  return [
    { ...d, range: first },
    { ...d, key: newKey(), range: second, choices: [FRAME_CHOICE], choiceId: FRAME_CHOICE.id },
  ];
}

export type SendResult =
  | { ok: true; comment: PrismCommentDto | null }
  | { ok: false; message: string; retry: boolean; conflict?: boolean };

function failure(err: unknown, repin: boolean): Extract<SendResult, { ok: false }> {
  // The words and the frozen frame stay in the draft; only posting is off.
  if (pausedBy(err, "review")) return { ok: false, retry: false, message: PAUSED_COPY.review };
  if (err instanceof ApiRequestError) {
    if (err.status === 401 || err.status === 403 || err.status === 404) {
      return {
        message: "Your access changed. Your text is kept here so you can copy it.",
        retry: false,
        ok: false,
      };
    }
    if (err.status === 409 && repin) {
      return {
        ok: false,
        retry: false,
        conflict: true,
        message: "Someone else moved this pin. The latest placement is loaded; pin it again.",
      };
    }
    if (err.status === 400 || err.status === 409) {
      return {
        ok: false,
        retry: false,
        message: "This spot can't be pinned on this version. Choose another layer or Frame only.",
      };
    }
  }
  return { ok: false, retry: true, message: "Couldn't post. Your note and its frame are kept." };
}

/** Posts a root (or puts a re-pin). A retry of the same draft sends the same key. */
export async function sendDraft(
  api: RantaiApi,
  scene: MotionScene,
  geometry: MotionGeometry,
  d: MotionDraft,
): Promise<SendResult> {
  const check = checkDraft(scene, geometry, d);
  if (!check.ok) {
    return { ok: false, retry: false, message: "Fix the range or target first." };
  }
  try {
    if (d.repin) {
      await api.putPrismCommentPlacement(
        d.prismId,
        d.repin.rootId,
        d.version,
        {
          anchor: check.anchor,
          expectedPlacementRevision: d.repin.expectedRevision,
        },
        d.key,
      );
      return { ok: true, comment: null };
    }
    const sent = nowMs();
    const comment = await api.createPrismComment(
      d.prismId,
      { version: d.version, anchorKind: "motion", anchor: check.anchor, body: d.text.trim() },
      d.key,
    );
    motionTelemetry().record("comment_ack", nowMs() - sent);
    return { ok: true, comment };
  } catch (err) {
    return failure(err, d.repin !== null);
  }
}

export interface ReplyDraft {
  key: string;
  text: string;
}

/** A reply to a motion root; replies carry their own key and inherit the root's anchor. */
export async function sendReply(
  api: RantaiApi,
  prismId: string,
  root: Pick<PrismCommentDto, "id" | "version">,
  reply: ReplyDraft,
): Promise<SendResult> {
  try {
    const sent = nowMs();
    const comment = await api.createPrismComment(
      prismId,
      { version: root.version, parentId: root.id, body: reply.text.trim() },
      reply.key,
    );
    motionTelemetry().record("comment_ack", nowMs() - sent);
    return { ok: true, comment };
  } catch (err) {
    return failure(err, false);
  }
}

/** The local storage a draft survives a refresh in; absent or blocked storage keeps it in memory. */
export interface DraftStore {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export function browserStore(): DraftStore | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

const draftSlot = (prismId: string) => `rantai.motion-review.draft:${prismId}`;
const replySlot = (prismId: string, rootId: string) =>
  `rantai.motion-review.reply:${prismId}:${rootId}`;
const seenSlot = (prismId: string) => `rantai.motion-review.seen:${prismId}`;

function read<T>(store: DraftStore | null, slot: string): T | null {
  try {
    const raw = store?.getItem(slot);
    return raw ? (JSON.parse(raw) as T) : null;
  } catch {
    return null;
  }
}

function write(store: DraftStore | null, slot: string, value: unknown) {
  try {
    if (value === null) store?.removeItem(slot);
    else store?.setItem(slot, JSON.stringify(value));
  } catch {
    // Full or blocked storage: the draft still lives in memory for this page.
  }
}

function isDraft(v: unknown, prismId: string): v is MotionDraft {
  if (!v || typeof v !== "object") return false;
  const d = v as Partial<MotionDraft>;
  return (
    d.prismId === prismId &&
    typeof d.key === "string" &&
    typeof d.text === "string" &&
    typeof d.version === "number" &&
    Array.isArray(d.choices) &&
    !!d.range
  );
}

export const drafts = {
  load(store: DraftStore | null, prismId: string): MotionDraft | null {
    const d = read<unknown>(store, draftSlot(prismId));
    return isDraft(d, prismId) ? { ...d, frameOnly: d.frameOnly === true } : null;
  },
  save(store: DraftStore | null, d: MotionDraft | null, prismId: string) {
    write(store, draftSlot(prismId), d && !d.repin && d.text.trim() ? d : null);
  },
  loadReply(store: DraftStore | null, prismId: string, rootId: string): ReplyDraft | null {
    const r = read<ReplyDraft>(store, replySlot(prismId, rootId));
    return r && typeof r.key === "string" && typeof r.text === "string" ? r : null;
  },
  saveReply(store: DraftStore | null, prismId: string, rootId: string, r: ReplyDraft | null) {
    write(store, replySlot(prismId, rootId), r?.text.trim() ? r : null);
  },
  /** The root revisions this browser has seen, for the new-discussion dot. */
  loadSeen(store: DraftStore | null, prismId: string): Record<string, number> {
    return read<Record<string, number>>(store, seenSlot(prismId)) ?? {};
  },
  saveSeen(store: DraftStore | null, prismId: string, seen: Record<string, number>) {
    write(store, seenSlot(prismId), seen);
  },
};
