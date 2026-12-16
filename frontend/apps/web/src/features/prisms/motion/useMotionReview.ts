// The review controller shared by the player (pins, markers, keys) and the comment drawer
// (composer, threads). It owns the draft, its persistence, the client keys and the commands the
// drawer sends the player; posting never reads the playhead, only the draft's frozen location.

import type { PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { useEffect, useMemo, useRef, useState } from "react";
import type { PrismCommentsController } from "../usePrismComments";
import { type FrameRange, rangeLabel, targetLabel } from "./anchor";
import {
  type DraftStatus,
  type MotionDraft,
  type ReplyDraft,
  browserStore,
  draftChoice,
  drafts,
  markIn,
  markOut,
  newDraft,
  newKey,
  sendDraft,
  sendReply,
  splitDraft,
  withBounds,
} from "./composer";
import { type MotionGeometry, evaluatorGeometry } from "./geometry";
import { type Capture, type FrozenFrame, captureChoices, layerChoices } from "./pins";
import type { PlayRange } from "./playback";
import {
  type MotionThreadView,
  type ReviewPin,
  motionThreadViews,
  reviewPins,
  sceneOf,
  scenesByVersion,
} from "./reviewModel";
import type { MotionScene } from "./scene";

/** What the drawer asks the player to do; `nonce` makes a repeated request run again. */
type CommandBody =
  | { version: number; kind: "seek"; frame: number }
  | { version: number; kind: "range"; range: PlayRange }
  | { version: number; kind: "stop" };
export type PlayerCommand = CommandBody & { nonce: number };

export interface PendingNote {
  key: string;
  body: string;
  time: string;
  target: string;
}

export interface MotionReview {
  prismId: string;
  version: number;
  latest: number;
  versions: readonly number[];
  scene: MotionScene | null;
  geometry: MotionGeometry | null;
  sceneFor: (version: number) => MotionScene | null;
  views: MotionThreadView[];
  pins: ReviewPin[];
  pending: PendingNote[];
  canEdit: boolean;
  activeId: string | null;
  draft: MotionDraft | null;
  status: DraftStatus;
  /** The draft is kept but its composer is closed. */
  dismissed: boolean;
  /** The next click on the film moves the draft's location (re-pin). */
  relocating: boolean;
  pinsOn: boolean;
  loopRange: PlayRange | null;
  command: PlayerCommand | null;
  replyTo: string | null;
  expanded: ReadonlySet<string>;
  replyDraft: (rootId: string) => ReplyDraft;
  replyStatus: DraftStatus;
  /** The player hands over how to freeze its picture, so the drawer's buttons pin the shown frame. */
  bindFreeze: (freeze: (() => FrozenFrame | null) | null) => void;
  capture: (c: Capture) => void;
  compose: (at?: FrozenFrame | null) => void;
  edit: (patch: Partial<Pick<MotionDraft, "text" | "choiceId">>) => void;
  setBounds: (start: number, endExclusive: number) => void;
  setRange: (range: FrameRange) => void;
  mark: (kind: "in" | "out", frame: number) => boolean;
  post: () => Promise<void>;
  split: () => Promise<void>;
  dismiss: () => void;
  resume: () => void;
  discard: () => void;
  postToOriginal: () => void;
  repinHere: () => void;
  startRepin: (rootId: string) => void;
  onEscape: () => boolean;
  select: (rootId: string) => void;
  playRange: (rootId: string) => void;
  exitRange: () => void;
  togglePins: () => void;
  toggleReplies: (rootId: string) => void;
  openReply: (rootId: string | null) => void;
  editReply: (rootId: string, text: string) => void;
  postReply: (rootId: string) => Promise<void>;
  setStatusOf: (rootId: string, status: "open" | "resolved") => Promise<void>;
  selectVersion: (version: number) => void;
}

interface Options {
  enabled: boolean;
  api: RantaiApi;
  prismId: string;
  version: number;
  versions: readonly PrismVersionDto[];
  cmt: PrismCommentsController;
  onSelectVersion: (version: number) => void;
  announce: (message: string) => void;
  /** Opens the review column when the player starts a comment. */
  reveal: () => void;
}

const store = browserStore();

export function useMotionReview(o: Options): MotionReview {
  const { api, prismId, version, cmt, announce } = o;
  const scenes = useMemo(
    () => scenesByVersion(o.enabled ? o.versions : []),
    [o.enabled, o.versions],
  );
  const scene = sceneOf(scenes, version);
  const geometry = useMemo(() => (scene ? evaluatorGeometry(scene) : null), [scene]);
  const geometries = useRef(new Map<number, MotionGeometry>());
  const geometryFor = (v: number) => {
    const s = sceneOf(scenes, v);
    if (!s) return null;
    const known = geometries.current.get(v);
    if (known) return known;
    const g = evaluatorGeometry(s);
    geometries.current.set(v, g);
    return g;
  };

  const [draft, setDraftState] = useState<MotionDraft | null>(() =>
    o.enabled ? drafts.load(store, prismId) : null,
  );
  const [dismissed, setDismissed] = useState(() => draft !== null);
  const [relocating, setRelocating] = useState(false);
  const [status, setStatus] = useState<DraftStatus>({ kind: "editing" });
  const [pinsOn, setPinsOn] = useState(true);
  const [loopRange, setLoopRange] = useState<PlayRange | null>(null);
  const [command, setCommand] = useState<PlayerCommand | null>(null);
  const [pending, setPending] = useState<PendingNote[]>([]);
  const [replyTo, setReplyTo] = useState<string | null>(null);
  const [replies, setReplies] = useState<Record<string, ReplyDraft>>({});
  const [replyStatus, setReplyStatus] = useState<DraftStatus>({ kind: "editing" });
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(new Set());
  const [seen, setSeen] = useState<Record<string, number>>(() => drafts.loadSeen(store, prismId));
  const freezer = useRef<(() => FrozenFrame | null) | null>(null);
  const nonce = useRef(0);

  const setDraft = (next: MotionDraft | null) => {
    setDraftState(next);
    drafts.save(store, next, prismId);
  };

  const views = useMemo(
    () => (o.enabled ? motionThreadViews(cmt.comments, version, scenes, seen) : []),
    [o.enabled, cmt.comments, version, scenes, seen],
  );
  const activeId = cmt.activeId;
  const pins = reviewPins(views, activeId);
  if (draft && !dismissed && draft.version === version && !draft.repin) {
    const choice = draftChoice(draft);
    if (choice.target.type !== "frame") {
      pins.push({
        id: `draft:${draft.key}`,
        label: "+",
        title: `Draft at ${draft.range.reference}`,
        draft: true,
        anchor: {
          sceneId: geometry?.shotIdAt(draft.range.reference) ?? "",
          startFrame: draft.range.start,
          endFrameExclusive: draft.range.endExclusive,
          target: choice.target,
        },
      });
    }
  }

  // The first visit marks every existing thread as seen; later changes earn the dot.
  const primed = useRef(Object.keys(seen).length > 0);
  useEffect(() => {
    if (primed.current || views.length === 0) return;
    primed.current = true;
    const next: Record<string, number> = {};
    for (const v of views) next[v.root.id] = v.root.revision ?? 0;
    setSeen(next);
    drafts.saveSeen(store, prismId, next);
  }, [views, prismId]);

  const markSeen = (rootId: string, revision: number) =>
    setSeen((s) => {
      const next = { ...s, [rootId]: Math.max(s[rootId] ?? 0, revision) };
      drafts.saveSeen(store, prismId, next);
      return next;
    });

  const send = (c: CommandBody) => {
    nonce.current += 1;
    setCommand({ ...c, nonce: nonce.current });
  };

  const open = (next: MotionDraft) => {
    setDraft(next);
    setDismissed(false);
    setRelocating(false);
    setStatus({ kind: "editing" });
    o.reveal();
  };

  /** Moves the draft to a new frozen location, keeping its words; a new place needs a new key. */
  const relocate = (at: FrozenFrame, choices: MotionDraft["choices"]) => {
    if (!draft) return;
    const next = newDraft({ prismId, ...at, choices, repin: draft.repin });
    open({ ...next, text: draft.text });
    announce(`Pinned to v${at.version} at frame ${at.frame}.`);
  };

  const busy = () => {
    if (!draft) return false;
    if (dismissed) {
      setDismissed(false);
      o.reveal();
      announce("Your draft is open again.");
    } else announce("Post or discard your comment first.");
    return true;
  };

  const compose = (at?: FrozenFrame | null) => {
    const frozen = at ?? freezer.current?.() ?? null;
    if (!geometry || !frozen) {
      announce("Wait for the film to load, then try again.");
      return;
    }
    const choices = layerChoices(geometry, frozen.frame);
    if (draft && relocating) return relocate(frozen, choices);
    if (busy()) return;
    const next = newDraft({ prismId, ...frozen, choices });
    open({ ...next, choiceId: "frame" });
  };

  const capture = (c: Capture) => {
    if (c.kind === "letterbox") return;
    if (c.kind === "unconfirmed") {
      announce("Wait for the film to load, then try again.");
      return;
    }
    const choices = captureChoices(c);
    if (draft && relocating) return relocate(c.at, choices);
    if (busy()) return;
    open(newDraft({ prismId, ...c.at, choices }));
  };

  const close = (message?: string) => {
    setDraft(null);
    setDismissed(false);
    setRelocating(false);
    setStatus({ kind: "editing" });
    if (message) announce(message);
  };

  const post = async () => {
    if (!draft || status.kind === "sending") return;
    const s = sceneOf(scenes, draft.version);
    const g = geometryFor(draft.version);
    if (!s || !g) {
      setStatus({ kind: "failed", retry: false, message: `v${draft.version} can't be pinned.` });
      return;
    }
    const note = pendingNote(draft, s);
    setStatus({ kind: "sending" });
    if (!draft.repin) setPending((p) => [...p.filter((x) => x.key !== draft.key), note]);
    const result = await sendDraft(api, s, g, draft);
    setPending((p) => p.filter((x) => x.key !== draft.key));
    if (!result.ok) {
      setStatus({ kind: "failed", message: result.message, retry: result.retry });
      if (result.conflict) await cmt.reload();
      return;
    }
    if (result.comment) {
      cmt.accept(result.comment);
      cmt.setActiveId(result.comment.id);
      markSeen(result.comment.id, result.comment.revision ?? 0);
    } else await cmt.reload();
    close(draft.repin ? `Re-pinned on v${draft.version}.` : "Comment posted.");
  };

  const split = async () => {
    const s = draft && sceneOf(scenes, draft.version);
    const halves = draft && s ? splitDraft(s, draft) : null;
    const g = draft ? geometryFor(draft.version) : null;
    if (!halves || !s || !g) return;
    const [first, second] = halves;
    setStatus({ kind: "sending" });
    for (const part of [first, second]) {
      const result = await sendDraft(api, s, g, part);
      if (!result.ok) {
        setDraft(part);
        setStatus({ kind: "failed", message: result.message, retry: result.retry });
        return;
      }
      if (result.comment) cmt.accept(result.comment);
    }
    close("Posted as two comments, one per shot.");
  };

  const edit: MotionReview["edit"] = (patch) => {
    if (!draft) return;
    setDraft({ ...draft, ...patch });
    if (status.kind === "failed" && !status.retry) setStatus({ kind: "editing" });
  };

  const exitRange = () => {
    setLoopRange(null);
    send({ version, kind: "stop" });
  };

  const discard = () => close("Draft discarded.");

  const onEscape = () => {
    if (loopRange) {
      exitRange();
      return true;
    }
    if (!draft || dismissed) return false;
    if (draft.text.trim()) {
      setDismissed(true);
      announce("Draft kept. Reopen it from Comments.");
    } else close();
    return true;
  };

  const select = (rootId: string) => {
    const view = views.find((v) => v.root.id === rootId);
    if (!view) return;
    cmt.setActiveId(rootId);
    markSeen(rootId, view.root.revision ?? 0);
    setLoopRange(null);
    const placed = view.placement.anchor;
    if (placed) send({ version, kind: "seek", frame: placed.startFrame });
    else if (view.original && !view.originalUnavailable) {
      if (view.root.version !== version) o.onSelectVersion(view.root.version);
      send({ version: view.root.version, kind: "seek", frame: view.original.startFrame });
    }
  };

  const playRange = (rootId: string) => {
    const anchor = views.find((v) => v.root.id === rootId)?.placement.anchor;
    if (!anchor) return;
    const range = { start: anchor.startFrame, endExclusive: anchor.endFrameExclusive };
    cmt.setActiveId(rootId);
    setLoopRange(range);
    send({ version, kind: "range", range });
  };

  const startRepin = (rootId: string) => {
    const view = views.find((v) => v.root.id === rootId);
    const frozen = freezer.current?.() ?? null;
    if (!view || !geometry || !frozen || busy()) return;
    const choices = layerChoices(geometry, frozen.frame);
    const was = view.original?.target;
    const same = was?.type === "layer" ? `layer:${was.layerId}` : "frame";
    const next = newDraft({
      prismId,
      ...frozen,
      choices,
      repin: { rootId, expectedRevision: view.placement.revision },
    });
    open({ ...next, choiceId: choices.some((c) => c.id === same) ? same : "frame" });
    setRelocating(true);
    cmt.setActiveId(rootId);
    announce("Click the film where this note belongs, or choose a layer.");
  };

  const replyDraft = (rootId: string) =>
    replies[rootId] ?? drafts.loadReply(store, prismId, rootId) ?? { key: newKey(), text: "" };

  const editReply = (rootId: string, text: string) => {
    const next = { ...replyDraft(rootId), text };
    setReplies((r) => ({ ...r, [rootId]: next }));
    drafts.saveReply(store, prismId, rootId, next);
    if (replyStatus.kind === "failed" && !replyStatus.retry) setReplyStatus({ kind: "editing" });
  };

  const postReply = async (rootId: string) => {
    const root = views.find((v) => v.root.id === rootId)?.root;
    const reply = replyDraft(rootId);
    if (!root || !reply.text.trim() || replyStatus.kind === "sending") return;
    setReplyStatus({ kind: "sending" });
    const result = await sendReply(api, prismId, root, reply);
    if (!result.ok) {
      setReplyStatus({ kind: "failed", message: result.message, retry: result.retry });
      return;
    }
    if (result.comment) cmt.accept(result.comment);
    cmt.accept({ ...root, revision: (root.revision ?? 0) + 1 });
    markSeen(rootId, (root.revision ?? 0) + 1);
    setReplies((r) => ({ ...r, [rootId]: { key: newKey(), text: "" } }));
    drafts.saveReply(store, prismId, rootId, null);
    setReplyStatus({ kind: "editing" });
    setReplyTo(null);
    setExpanded((e) => new Set(e).add(rootId));
    announce("Reply posted.");
  };

  const versionNumbers = o.versions.map((v) => v.version).sort((a, b) => a - b);
  return {
    prismId,
    version,
    latest: versionNumbers.at(-1) ?? version,
    versions: versionNumbers,
    scene,
    geometry,
    sceneFor: (v) => sceneOf(scenes, v),
    views,
    pins,
    pending,
    canEdit: cmt.canResolve,
    activeId,
    draft,
    status,
    dismissed,
    relocating,
    pinsOn,
    loopRange,
    command,
    replyTo,
    expanded,
    replyDraft,
    replyStatus,
    bindFreeze: (f) => {
      freezer.current = f;
    },
    capture,
    compose,
    edit,
    setBounds: (start, endExclusive) => draft && setDraft(withBounds(draft, start, endExclusive)),
    setRange: (range) => draft && setDraft({ ...draft, range }),
    mark: (kind, frame) => {
      if (!draft) return false;
      const next = kind === "in" ? markIn(draft, frame) : markOut(draft, frame);
      if (!next) {
        announce(
          kind === "in"
            ? "A range can't start after its pinned frame."
            : "A range can't end before its pinned frame.",
        );
        return false;
      }
      setDraft(next);
      return true;
    },
    post,
    split,
    dismiss: () => {
      if (!draft) return;
      if (draft.text.trim()) setDismissed(true);
      else close();
    },
    resume: () => {
      setDismissed(false);
      o.reveal();
    },
    discard,
    postToOriginal: () => void post(),
    repinHere: () => {
      const frozen = freezer.current?.() ?? null;
      if (!draft || !geometry || !frozen) return;
      relocate(frozen, layerChoices(geometry, frozen.frame));
      setRelocating(true);
    },
    startRepin,
    onEscape,
    select,
    playRange,
    exitRange,
    togglePins: () => setPinsOn((v) => !v),
    toggleReplies: (rootId) =>
      setExpanded((e) => {
        const next = new Set(e);
        if (!next.delete(rootId)) next.add(rootId);
        return next;
      }),
    openReply: (rootId) => {
      setReplyTo(rootId);
      setReplyStatus({ kind: "editing" });
      if (rootId) {
        const view = views.find((v) => v.root.id === rootId);
        if (view) markSeen(rootId, view.root.revision ?? 0);
      }
    },
    editReply,
    postReply,
    setStatusOf: async (rootId, next) => {
      await cmt.setStatus(rootId, next);
      announce(next === "resolved" ? "Resolved. Find it under Resolved." : "Comment reopened.");
    },
    selectVersion: o.onSelectVersion,
  };
}

function pendingNote(d: MotionDraft, scene: MotionScene): PendingNote {
  return {
    key: d.key,
    body: d.text.trim(),
    time: rangeLabel(d.range.start, d.range.endExclusive, scene.fps),
    target: targetLabel(draftChoice(d).target, scene),
  };
}
