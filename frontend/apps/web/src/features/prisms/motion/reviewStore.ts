// The review controller shared by the player (pins, markers, keys) and the comment drawer
// (composer, threads). It is a plain store, so tests drive it without a DOM. It owns the draft,
// its persistence, the client keys and the commands the drawer sends the player; posting never
// reads the playhead, only the draft's frozen location.

import type { PrismCommentDto, PrismVersionDto, RantaiApi } from "@rantai/api-client";
import { type FrameRange, rangeLabel, targetLabel } from "./anchor";
import {
  type DraftStatus,
  type DraftStore,
  type MotionDraft,
  type ReplyDraft,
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
  withChangedKey,
} from "./composer";
import { type EngineState, type SceneCheck, geometryCache } from "./engine";
import type { MotionGeometry } from "./geometry";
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
import { checkSavedVersion } from "./versionIdentity";

type CommandBody =
  | { version: number; kind: "seek"; frame: number }
  | { version: number; kind: "range"; range: PlayRange }
  | { version: number; kind: "stop" };
/** What the drawer asks the player to do; `nonce` makes a repeated request run again. */
export type PlayerCommand = CommandBody & { nonce: number };

export interface PendingNote {
  key: string;
  body: string;
  time: string;
  target: string;
}

export interface ReviewCore {
  prismId: string;
  version: number;
  latest: number;
  versions: readonly number[];
  scene: MotionScene | null;
  /** Null while the engine loads or when the version can't play; frame-only without the engine. */
  geometry: MotionGeometry | null;
  engine: EngineState["status"];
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
  /** Escape: leaves a range loop, or closes the composer; a draft with words is kept, never lost. */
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

/** What the store reads from the page each render. */
export interface ReviewInputs {
  enabled: boolean;
  version: number;
  versions: readonly PrismVersionDto[];
  comments: readonly PrismCommentDto[];
  activeId: string | null;
  canEdit: boolean;
  /** The page's engine: it answers geometry for every version. */
  engine: EngineState;
}

/** What the store asks the page to do. */
export interface ReviewDeps {
  api: RantaiApi;
  prismId: string;
  storage: DraftStore | null;
  announce: (message: string) => void;
  reveal: () => void;
  selectVersion: (version: number) => void;
  accept: (comment: PrismCommentDto) => void;
  reload: () => Promise<void>;
  setActiveId: (id: string | null) => void;
  setStatus: (id: string, status: "open" | "resolved") => Promise<void>;
}

interface State {
  draft: MotionDraft | null;
  status: DraftStatus;
  dismissed: boolean;
  relocating: boolean;
  pinsOn: boolean;
  loopRange: PlayRange | null;
  command: PlayerCommand | null;
  pending: PendingNote[];
  replyTo: string | null;
  replies: Record<string, ReplyDraft>;
  replyStatus: DraftStatus;
  expanded: ReadonlySet<string>;
  seen: Record<string, number>;
}

export interface ReviewStore {
  getSnapshot: () => ReviewCore;
  subscribe: (listener: () => void) => () => void;
  /** Takes the page's current inputs; the next snapshot reflects them. Never notifies. */
  sync: (inputs: ReviewInputs) => void;
}

const EDITING: DraftStatus = { kind: "editing" };

export function createReviewStore(depsOf: () => ReviewDeps, initial: ReviewInputs): ReviewStore {
  const first = depsOf();
  const restored = initial.enabled ? drafts.load(first.storage, first.prismId) : null;
  let s: State = {
    draft: restored,
    status: EDITING,
    dismissed: restored !== null,
    relocating: false,
    pinsOn: true,
    loopRange: null,
    command: null,
    pending: [],
    replyTo: null,
    replies: {},
    replyStatus: EDITING,
    expanded: new Set(),
    seen: drafts.loadSeen(first.storage, first.prismId),
  };
  let inputs = initial;
  let scenes: Map<number, SceneCheck> = new Map();
  let scenesOf: { versions: readonly PrismVersionDto[]; engine: EngineState } | null = null;
  const geometries = geometryCache();
  let snapshot: ReviewCore | null = null;
  let nonce = 0;
  let freezer: (() => FrozenFrame | null) | null = null;
  let primed = Object.keys(s.seen).length > 0;
  const listeners = new Set<() => void>();

  const deps = depsOf;
  const sceneFor = (v: number) => sceneOf(scenes, v);
  const forget = () => geometries.forget();
  const geometryFor = (v: number) => {
    const scene = sceneFor(v);
    const version = inputs.versions.find((item) => item.version === v);
    const allowObjects =
      inputs.engine.status !== "ready" ||
      (version !== undefined && checkSavedVersion(version, inputs.engine).ok);
    return geometries.get(inputs.engine, v, scene, allowObjects);
  };

  const set = (patch: Partial<State>) => {
    s = { ...s, ...patch };
    if ("draft" in patch) drafts.save(deps().storage, s.draft, deps().prismId);
    snapshot = null;
    for (const l of [...listeners]) l();
  };
  const announce = (message: string) => deps().announce(message);
  const views = () => (snapshot ?? build()).views;
  const viewOf = (rootId: string) => views().find((v) => v.root.id === rootId);

  const markSeen = (rootId: string, revision: number) => {
    const seen = { ...s.seen, [rootId]: Math.max(s.seen[rootId] ?? 0, revision) };
    drafts.saveSeen(deps().storage, deps().prismId, seen);
    set({ seen });
  };

  const send = (c: CommandBody) => {
    nonce += 1;
    set({ command: { ...c, nonce } });
  };

  const open = (draft: MotionDraft, patch: Partial<State> = {}) => {
    set({ draft, dismissed: false, relocating: false, status: EDITING, ...patch });
    deps().reveal();
  };

  /** Moves the draft to a new frozen location, keeping its words; a new place needs a new key. */
  const relocate = (at: FrozenFrame, choices: MotionDraft["choices"], keep = false) => {
    if (!s.draft) return;
    const next = newDraft({ prismId: deps().prismId, ...at, choices, repin: s.draft.repin });
    open({ ...next, text: s.draft.text }, { relocating: keep });
    announce(`Pinned to v${at.version} at frame ${at.frame}.`);
  };

  /** A second comment waits for the first; a dismissed draft simply reopens. */
  const busy = () => {
    if (!s.draft) return false;
    if (s.dismissed) {
      set({ dismissed: false });
      deps().reveal();
      announce("Your draft is open again.");
    } else announce("Post or discard your comment first.");
    return true;
  };

  const close = (message?: string) => {
    set({ draft: null, dismissed: false, relocating: false, status: EDITING });
    if (message) announce(message);
  };

  const exitRange = () => {
    set({ loopRange: null });
    send({ version: inputs.version, kind: "stop" });
  };

  const post = async () => {
    const draft = s.draft;
    if (!draft || s.status.kind === "sending") return;
    const scene = sceneFor(draft.version);
    const geometry = geometryFor(draft.version);
    if (!scene || !geometry) {
      set({
        status: { kind: "failed", retry: false, message: `v${draft.version} can't be pinned.` },
      });
      return;
    }
    const note: PendingNote = {
      key: draft.key,
      body: draft.text.trim(),
      time: rangeLabel(draft.range.start, draft.range.endExclusive, scene.fps),
      target: targetLabel(draftChoice(draft).target, scene),
    };
    set({
      status: { kind: "sending" },
      pending: draft.repin ? s.pending : [...s.pending.filter((p) => p.key !== draft.key), note],
    });
    const result = await sendDraft(deps().api, scene, geometry, draft);
    set({ pending: s.pending.filter((p) => p.key !== draft.key) });
    if (!result.ok) {
      set({ status: { kind: "failed", message: result.message, retry: result.retry } });
      if (result.conflict) await deps().reload();
      return;
    }
    if (result.comment) {
      deps().accept(result.comment);
      deps().setActiveId(result.comment.id);
      markSeen(result.comment.id, result.comment.revision ?? 0);
    } else await deps().reload();
    close(draft.repin ? `Re-pinned on v${draft.version}.` : "Comment posted.");
  };

  const split = async () => {
    const draft = s.draft;
    const scene = draft && sceneFor(draft.version);
    const geometry = draft && geometryFor(draft.version);
    const halves = draft && scene ? splitDraft(scene, draft) : null;
    if (!halves || !scene || !geometry) return;
    set({ status: { kind: "sending" } });
    for (const part of halves) {
      const result = await sendDraft(deps().api, scene, geometry, part);
      if (!result.ok) {
        set({
          draft: part,
          status: { kind: "failed", message: result.message, retry: result.retry },
        });
        return;
      }
      if (result.comment) deps().accept(result.comment);
    }
    close("Posted as two comments, one per shot.");
  };

  const compose = (at?: FrozenFrame | null) => {
    // Only an engine-presented frame can carry a comment; timing parsed from the body is not one.
    if (inputs.engine.status === "failed") {
      announce("The player didn't start, so new comments are off.");
      return;
    }
    const frozen = at ?? freezer?.() ?? null;
    const geometry = geometryFor(inputs.version);
    if (!geometry || !frozen) {
      announce("The frame isn't on screen yet. Try again.");
      return;
    }
    const choices = layerChoices(geometry, frozen.frame);
    if (s.draft && s.relocating) return relocate(frozen, choices, true);
    if (busy()) return;
    open({ ...newDraft({ prismId: deps().prismId, ...frozen, choices }), choiceId: "frame" });
  };

  const capture = (c: Capture) => {
    if (c.kind === "letterbox") return;
    if (c.kind === "unconfirmed") {
      announce("The frame isn't on screen yet. Try again.");
      return;
    }
    const choices = captureChoices(c);
    if (s.draft && s.relocating) return relocate(c.at, choices);
    if (busy()) return;
    open(newDraft({ prismId: deps().prismId, ...c.at, choices }));
  };

  const replyDraft = (rootId: string): ReplyDraft =>
    s.replies[rootId] ??
    drafts.loadReply(deps().storage, deps().prismId, rootId) ?? { key: newKey(), text: "" };

  const postReply = async (rootId: string) => {
    const root = viewOf(rootId)?.root;
    const reply = replyDraft(rootId);
    if (!root || !reply.text.trim() || s.replyStatus.kind === "sending") return;
    set({ replies: { ...s.replies, [rootId]: reply }, replyStatus: { kind: "sending" } });
    const result = await sendReply(deps().api, deps().prismId, root, reply);
    if (!result.ok) {
      set({ replyStatus: { kind: "failed", message: result.message, retry: result.retry } });
      return;
    }
    if (result.comment) deps().accept(result.comment);
    const revision = (root.revision ?? 0) + 1;
    deps().accept({ ...root, revision });
    markSeen(rootId, revision);
    drafts.saveReply(deps().storage, deps().prismId, rootId, null);
    set({
      replies: { ...s.replies, [rootId]: { key: newKey(), text: "" } },
      replyStatus: EDITING,
      replyTo: null,
      expanded: new Set(s.expanded).add(rootId),
    });
    announce("Reply posted.");
  };

  const actions = {
    bindFreeze: (f: (() => FrozenFrame | null) | null) => {
      freezer = f;
    },
    capture,
    compose,
    edit: (patch: Partial<Pick<MotionDraft, "text" | "choiceId">>) => {
      if (!s.draft) return;
      const clear = s.status.kind === "failed" && !s.status.retry;
      const draft = withChangedKey(s.draft, { ...s.draft, ...patch });
      set({ draft, ...(clear ? { status: EDITING } : {}) });
    },
    setBounds: (start: number, endExclusive: number) => {
      if (s.draft) {
        set({ draft: withChangedKey(s.draft, withBounds(s.draft, start, endExclusive)) });
      }
    },
    setRange: (range: FrameRange) => {
      if (s.draft) set({ draft: withChangedKey(s.draft, { ...s.draft, range }) });
    },
    mark: (kind: "in" | "out", frame: number) => {
      if (!s.draft) return false;
      const next = kind === "in" ? markIn(s.draft, frame) : markOut(s.draft, frame);
      if (!next) {
        announce(
          kind === "in"
            ? "A range can't start after its pinned frame."
            : "A range can't end before its pinned frame.",
        );
        return false;
      }
      set({ draft: withChangedKey(s.draft, next) });
      return true;
    },
    post,
    split,
    dismiss: () => {
      if (!s.draft) return;
      if (s.draft.text.trim()) set({ dismissed: true });
      else close();
    },
    resume: () => {
      set({ dismissed: false });
      deps().reveal();
    },
    discard: () => close("Draft discarded."),
    postToOriginal: () => void post(),
    repinHere: () => {
      const frozen = freezer?.() ?? null;
      const geometry = geometryFor(inputs.version);
      if (!s.draft || !geometry || !frozen) return;
      relocate(frozen, layerChoices(geometry, frozen.frame), true);
    },
    startRepin: (rootId: string) => {
      const view = viewOf(rootId);
      const frozen = freezer?.() ?? null;
      const geometry = geometryFor(inputs.version);
      if (!view || !geometry || !frozen || busy()) return;
      const choices = layerChoices(geometry, frozen.frame);
      const was = view.original?.target;
      const same = was?.type === "layer" ? `layer:${was.layerId}` : "frame";
      const draft = newDraft({
        prismId: deps().prismId,
        ...frozen,
        choices,
        repin: { rootId, expectedRevision: view.placement.revision },
      });
      open(
        { ...draft, choiceId: choices.some((c) => c.id === same) ? same : "frame" },
        { relocating: true },
      );
      deps().setActiveId(rootId);
      announce("Click the film where this note belongs, or choose a layer.");
    },
    onEscape: () => {
      if (s.loopRange) {
        exitRange();
        return true;
      }
      if (!s.draft || s.dismissed) return false;
      if (s.draft.text.trim()) {
        set({ dismissed: true });
        announce("Draft kept. Reopen it from Comments.");
      } else close();
      return true;
    },
    select: (rootId: string) => {
      const view = viewOf(rootId);
      if (!view) return;
      deps().setActiveId(rootId);
      markSeen(rootId, view.root.revision ?? 0);
      set({ loopRange: null });
      const placed = view.placement.anchor;
      if (placed) send({ version: inputs.version, kind: "seek", frame: placed.startFrame });
      else if (view.original && !view.originalUnavailable) {
        if (view.root.version !== inputs.version) deps().selectVersion(view.root.version);
        send({ version: view.root.version, kind: "seek", frame: view.original.startFrame });
      }
    },
    playRange: (rootId: string) => {
      const anchor = viewOf(rootId)?.placement.anchor;
      if (!anchor) return;
      const range = { start: anchor.startFrame, endExclusive: anchor.endFrameExclusive };
      deps().setActiveId(rootId);
      set({ loopRange: range });
      send({ version: inputs.version, kind: "range", range });
    },
    exitRange,
    togglePins: () => set({ pinsOn: !s.pinsOn }),
    toggleReplies: (rootId: string) => {
      const expanded = new Set(s.expanded);
      if (!expanded.delete(rootId)) expanded.add(rootId);
      set({ expanded });
    },
    openReply: (rootId: string | null) => {
      set({ replyTo: rootId, replyStatus: EDITING });
      const view = rootId ? viewOf(rootId) : undefined;
      if (view) markSeen(view.root.id, view.root.revision ?? 0);
    },
    editReply: (rootId: string, text: string) => {
      const next = { ...replyDraft(rootId), text };
      drafts.saveReply(deps().storage, deps().prismId, rootId, next);
      const clear = s.replyStatus.kind === "failed" && !s.replyStatus.retry;
      set({
        replies: { ...s.replies, [rootId]: next },
        ...(clear ? { replyStatus: EDITING } : {}),
      });
    },
    postReply,
    setStatusOf: async (rootId: string, status: "open" | "resolved") => {
      await deps().setStatus(rootId, status);
      announce(status === "resolved" ? "Resolved. Find it under Resolved." : "Comment reopened.");
    },
    selectVersion: (v: number) => deps().selectVersion(v),
    replyDraft,
    sceneFor,
  };

  function build(): ReviewCore {
    if (scenesOf?.versions !== inputs.versions || scenesOf.engine !== inputs.engine) {
      scenesOf = { versions: inputs.versions, engine: inputs.engine };
      scenes = scenesByVersion(inputs.enabled ? inputs.versions : [], inputs.engine);
      forget();
    }
    const { version } = inputs;
    const geometry = geometryFor(version);
    const views = inputs.enabled ? motionThreadViews(inputs.comments, version, scenes, s.seen) : [];
    const pins = reviewPins(views, inputs.activeId);
    const draft = s.draft;
    if (draft && !s.dismissed && draft.version === version && !draft.repin) {
      const choice = draftChoice(draft);
      if (choice.target.type !== "frame") {
        pins.push({
          id: `draft:${draft.key}`,
          label: "+",
          title: "Your draft",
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
    const numbers = inputs.versions.map((v) => v.version).sort((a, b) => a - b);
    return {
      ...actions,
      prismId: deps().prismId,
      version,
      latest: numbers.at(-1) ?? version,
      versions: numbers,
      scene: sceneFor(version),
      geometry,
      engine: inputs.engine.status,
      views,
      pins,
      pending: s.pending,
      canEdit: inputs.canEdit,
      activeId: inputs.activeId,
      draft,
      status: s.status,
      dismissed: s.dismissed,
      relocating: s.relocating,
      pinsOn: s.pinsOn,
      loopRange: s.loopRange,
      command: s.command,
      replyTo: s.replyTo,
      expanded: s.expanded,
      replyStatus: s.replyStatus,
    };
  }

  return {
    getSnapshot: () => {
      if (!snapshot) {
        snapshot = build();
        // The first visit marks every existing thread as seen; later changes earn the dot.
        if (!primed && snapshot.views.length > 0) {
          primed = true;
          const seen: Record<string, number> = {};
          for (const v of snapshot.views) seen[v.root.id] = v.root.revision ?? 0;
          drafts.saveSeen(deps().storage, deps().prismId, seen);
          s = { ...s, seen };
          snapshot = build();
        }
      }
      return snapshot;
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    sync: (next) => {
      const same =
        next.enabled === inputs.enabled &&
        next.version === inputs.version &&
        next.versions === inputs.versions &&
        next.comments === inputs.comments &&
        next.activeId === inputs.activeId &&
        next.canEdit === inputs.canEdit &&
        next.engine === inputs.engine;
      if (same) return;
      inputs = next;
      snapshot = null;
    },
  };
}
