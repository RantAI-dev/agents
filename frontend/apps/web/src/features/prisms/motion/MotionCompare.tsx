import { Button, Segmented, cx } from "@rantai/ui";
import { type KeyboardEvent, useEffect, useMemo, useReducer, useRef, useState } from "react";
import { CanvasGlyph } from "../canvasGlyphs";
import "./motionPlayer.css";
import "./motionRevise.css";
import {
  type CompareSide,
  type CompareSync,
  afterSlotKey,
  afterSlotReady,
  changeRange,
  changedOutlines,
  compareEscapeDecision,
  createCompareSync,
  createLineageMaps,
  firstChanged,
  inFrames,
} from "./compare";
import { useMotionEngine } from "./engine";
import type { MotionGeometry } from "./geometry";
import { clampFrame, formatTime, keyAction, stepFrame } from "./playback";
import {
  type AfterAcknowledgement,
  type CompareView,
  proposalCompareBuildKey,
} from "./reviseStore";
import { type MotionScene, shotAt } from "./scene";
import { motionTelemetry, nowMs } from "./telemetry";
import { type MotionMedia, ratioStyle, screenStyle, useMotionStage } from "./useMotionStage";

export interface MotionCompareProps {
  compare: CompareView;
  title: string;
  prismId: string;
  version: number;
  media?: MotionMedia | undefined;
  beforeMedia?: MotionMedia | undefined;
  afterMedia?: MotionMedia | undefined;
  onAfterVerified?: ((proof: AfterAcknowledgement) => void) | undefined;
  onAfterInvalidated?: ((proposalId?: string, generation?: number) => void) | undefined;
  /** Leaves the comparison without accepting or discarding; focus returns to the film. */
  onLeave?: (() => void) | undefined;
  /** False while the comparison sits in a hidden tab: no proof may arm or verify. */
  active?: boolean | undefined;
  /** Reports mounted/visible lifecycle so a hidden or unmounted comparison drops its proof. */
  onCompareVisible?: ((visible: boolean) => void) | undefined;
}

/**
 * Engine geometry for one side, freed with it; null while the engine can't answer. Made and freed
 * by the same effect: StrictMode's extra unmount would otherwise free one that is still in use.
 */
function useSideGeometry(scene: MotionScene | null): MotionGeometry | null {
  const engine = useMotionEngine();
  const [geometry, setGeometry] = useState<MotionGeometry | null>(null);
  useEffect(() => {
    if (engine.status !== "ready" || !scene) return;
    let made: MotionGeometry | null = null;
    try {
      made = engine.geometryOf(scene);
    } catch {
      made = null;
    }
    setGeometry(made);
    return () => {
      setGeometry(null);
      made?.dispose();
    };
  }, [engine, scene]);
  return geometry;
}

/**
 * Before and After of a proposal on the WebAssembly engine, held on one frame. Changed frames are
 * marked on the scrubber and changed layers are outlined on the paused picture.
 */
export function MotionCompare({
  compare,
  title,
  prismId,
  version,
  media,
  beforeMedia,
  afterMedia,
  onAfterVerified,
  onAfterInvalidated,
  onLeave,
  active = true,
  onCompareVisible,
}: MotionCompareProps) {
  const after = compare.after.ok ? compare.after.scene : null;
  const before = compare.before;
  // A candidate the engine refused never takes the screen; Before is all there is to show.
  const opening: CompareSide = after ? "after" : "before";
  const maps = useMemo(() => {
    if (!after) return null;
    if (compare.lineageMaps !== undefined) return compare.lineageMaps;
    return createLineageMaps(compare.baseVersion, compare.nextVersion, [
      {
        fromVersion: compare.baseVersion,
        toVersion: compare.nextVersion,
        fromScene: before,
        toScene: after,
        lineage: compare.lineage,
      },
    ]);
  }, [
    after,
    before,
    compare.baseVersion,
    compare.nextVersion,
    compare.lineage,
    compare.lineageMaps,
  ]);
  const sync = useMemo(
    () =>
      createCompareSync(opening, (frame, from) => {
        if (!maps) return null;
        return from === "before" ? maps.toAfter(frame) : maps.toBefore(frame);
      }),
    [opening, maps],
  );
  // Changed frames come on the candidate's timeline; Before maps the same moments only through
  // validated server lineage.
  const bands = useMemo(() => {
    if (!after) return { before: [], after: [] };
    return {
      before: maps ? maps.toBeforeSpans(compare.frames) : [],
      after: compare.frames,
    };
  }, [after, maps, compare.frames]);
  const [, redraw] = useReducer((n: number) => n + 1, 0);
  const [side, setSide] = useState<CompareSide>(opening);
  const shownScene = side === "after" && after ? after : before;
  const frames = bands[side];
  const total = shownScene.durationFrames;
  const last = total - 1;
  const fps = shownScene.fps;
  const state = sync.state(side);
  const settled = state.ready && !state.pending && state.exact !== false;
  const frame = settled ? state.frame : sync.frame;
  const playing = state.playing;
  const geometry = { before: useSideGeometry(before), after: useSideGeometry(after) };
  const opened = useRef(false);
  const toggled = useRef<number | null>(null);
  useEffect(() => {
    if (!active) {
      onAfterInvalidated?.(compare.proposalId);
      return;
    }
    if (side !== "after" || !after) onAfterInvalidated?.(compare.proposalId);
  }, [active, side, after, compare.proposalId, onAfterInvalidated]);
  useEffect(() => {
    onCompareVisible?.(active);
    return () => onCompareVisible?.(false);
  }, [active, onCompareVisible]);

  // Open on the first changed frame, so the edit is on screen without hunting for it.
  useEffect(() => {
    if (opened.current) return;
    opened.current = true;
    sync.seek(firstChanged(bands[opening]));
    redraw();
  }, [sync, bands, opening]);

  const seek = (to: number) => {
    sync.seek(clampFrame(to, total));
    redraw();
  };
  const swap = (to: CompareSide) => {
    if (to === side || !sync.swap(to)) return;
    toggled.current = nowMs();
    setSide(to);
  };
  const linked = after !== null && sync.linked;
  // `compare_toggle`: from the switch to the first paint of the other cut at the same frame.
  // biome-ignore lint/correctness/useExhaustiveDependencies: `side` re-checks after each switch
  useEffect(() => {
    const at = toggled.current;
    if (at === null || !state.ready || state.frame !== sync.frame) return;
    toggled.current = null;
    requestAnimationFrame(() => motionTelemetry().record("compare_toggle", nowMs() - at));
  }, [side, state.ready, state.frame, sync]);
  const toggle = () => (playing ? sync.pause() : sync.play(null));
  const change = changeRange(frames, total);
  const time = formatTime(frame, fps);
  const shot = shotAt(shownScene, frame);
  const outlines = playing
    ? []
    : changedOutlines(geometry[side], frame, inFrames(frames, frame) ? compare.layers : []);
  const names = outlines
    .map((o) => shownScene.scenes.flatMap((s) => s.layers).find((l) => l.id === o.layerId)?.name)
    .filter(Boolean);

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.ctrlKey || e.altKey || e.metaKey) return;
    if (e.key === "Escape") {
      const target = e.target;
      const nestedPicker =
        typeof Element !== "undefined" &&
        target instanceof Element &&
        target.closest('select, [role="listbox"], [role="menu"]') !== null;
      if (
        compareEscapeDecision({ defaultPrevented: e.defaultPrevented, nestedPicker }) === "ignore"
      ) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      sync.pause();
      onLeave?.();
      return;
    }
    if (e.target instanceof HTMLInputElement && e.key !== " ") return;
    const action = keyAction(e.key, e.shiftKey);
    if (!action) return;
    e.preventDefault();
    if (action.kind === "toggle") toggle();
    else if (action.kind === "edge") seek(action.end ? last : 0);
    else seek(stepFrame(frame, action.delta * (action.seconds ? fps : 1), total));
  };

  return (
    <section
      className="mp mc"
      style={ratioStyle(before)}
      aria-label={`${title}: compare v${version} with the preview`}
      // biome-ignore lint/a11y/noNoninteractiveTabindex: the comparison takes Space and the arrow keys when focused, like the player
      tabIndex={0}
      onKeyDown={onKeyDown}
    >
      <div className="mc-head">
        <Segmented
          label="Cut on screen"
          className="mc-switch"
          value={side}
          onChange={swap}
          options={[
            {
              value: "before",
              label: `Before · v${version}`,
              disabled: side === "after" && !linked,
            },
            {
              value: "after",
              label: `After · v${compare.nextVersion}`,
              disabled: !after || (side === "before" && !linked),
            },
          ]}
        />
        {after && linked ? (
          <span className="mc-head__hint">Both cuts stay at the same moment.</span>
        ) : after ? (
          <output className="mc-head__hint">
            {side === "after"
              ? `This moment isn't in v${version}.`
              : `This moment isn't in the preview.`}
          </output>
        ) : (
          <span className="mc-head__hint" role="alert">
            {`The preview can't play (${compare.after.ok ? "" : compare.after.code}). Discard it and ask again.`}
          </span>
        )}
      </div>
      <div className="mp-stage">
        <div className="mp-frame mc-frame" style={screenStyle(before)}>
          <CompareStage
            side="before"
            scene={before}
            label={`Before, v${version}`}
            buildKey={compare.beforeBuildKey ?? `${prismId}:${version}`}
            version={version}
            media={beforeMedia ?? media}
            visible={active && side === "before"}
            sync={sync}
            onChange={redraw}
          />
          {after ? (
            <CompareStage
              side="after"
              scene={after}
              label={`After, preview of v${compare.nextVersion}`}
              buildKey={
                compare.afterBuildKey ?? proposalCompareBuildKey(prismId, compare.proposalId)
              }
              version={compare.nextVersion}
              media={afterMedia ?? media}
              visible={active && side === "after"}
              sync={sync}
              onChange={redraw}
              acknowledgement={{
                proposalId: compare.proposalId,
                candidateDigest: compare.candidateDigest,
                baseVersion: compare.baseVersion,
                nextVersion: compare.nextVersion,
                slotEpoch: compare.slotEpoch,
              }}
              onVerified={onAfterVerified}
              onInvalidated={onAfterInvalidated}
            />
          ) : null}
          {outlines.length > 0 ? (
            <svg
              className="mc-outlines"
              viewBox={`0 0 ${shownScene.width} ${shownScene.height}`}
              preserveAspectRatio="none"
              aria-hidden="true"
            >
              {outlines.map((o) => (
                <polygon key={o.layerId} points={o.points} />
              ))}
            </svg>
          ) : null}
        </div>
        <span className="sr-only" aria-live="polite">
          {names.length ? `Changed here: ${names.join(", ")}.` : ""}
        </span>
      </div>
      <div className="mp-controls">
        <fieldset className="mp-bar">
          <legend className="sr-only">Compare playback</legend>
          <IconButton
            glyph={playing ? "pause" : "play"}
            label={playing ? "Pause" : "Play"}
            onClick={toggle}
            disabled={!state.ready}
          />
          <IconButton
            glyph="frame-back"
            label="Previous frame"
            onClick={() => seek(frame - 1)}
            disabled={!state.ready || frame === 0}
          />
          <IconButton
            glyph="frame-next"
            label="Next frame"
            onClick={() => seek(frame + 1)}
            disabled={!state.ready || frame === last}
          />
          <span className="mp-time rai-mono">
            {time}
            <span className="mp-time__total"> / {formatTime(total, fps)}</span>
            <span className="mp-time__frame"> · f{frame}</span>
          </span>
          <span className="mp-grow" />
          {change ? (
            <Button
              size="sm"
              variant="ghost"
              icon={<CanvasGlyph name="loop" size={13} />}
              disabled={!state.ready}
              onClick={() => {
                sync.seek(change.start);
                sync.play(change);
              }}
            >
              Play change
            </Button>
          ) : null}
        </fieldset>
        <div className="mc-track">
          <input
            type="range"
            className="mp-scrub"
            min={0}
            max={last}
            step={1}
            value={frame}
            disabled={!state.ready}
            aria-label="Frame"
            aria-valuetext={`${shot?.name ?? ""}, ${time}, frame ${frame} of ${last}${
              inFrames(frames, frame) ? ", changed" : ""
            }`}
            onPointerDown={() => sync.pause()}
            onChange={(e) => seek(Number(e.target.value))}
          />
          <div className="mc-bands" aria-hidden="true">
            {frames.map(([a, b]) => (
              <span
                key={`${a}-${b}`}
                className="mc-band"
                style={{ left: `${(a / total) * 100}%`, width: `${((b - a) / total) * 100}%` }}
              />
            ))}
          </div>
        </div>
        <ol className="mp-shots" aria-label="Shots">
          {shownScene.scenes.map((s) => (
            <li key={s.id} style={{ flexGrow: s.durationFrames }}>
              <button
                type="button"
                className={cx("mp-shot", shot?.id === s.id && "mp-shot--current")}
                aria-current={shot?.id === s.id ? "step" : undefined}
                disabled={!state.ready}
                onClick={() => seek(s.startFrame)}
              >
                <span className="mp-shot__name">{s.name}</span>
                <span className="mp-shot__at rai-mono">{formatTime(s.startFrame, fps)}</span>
              </button>
            </li>
          ))}
        </ol>
      </div>
    </section>
  );
}

function IconButton({
  glyph,
  label,
  onClick,
  disabled,
}: {
  glyph: "play" | "pause" | "frame-back" | "frame-next";
  label: string;
  onClick: () => void;
  disabled: boolean;
}) {
  return (
    <button
      type="button"
      className="mp-btn"
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={onClick}
    >
      <CanvasGlyph name={glyph} size={17} />
    </button>
  );
}

/** One cut's engine player, stacked under the other; only the visible one takes the eye. */
function CompareStage({
  side,
  scene,
  label,
  buildKey,
  version,
  media,
  visible,
  sync,
  onChange,
  acknowledgement,
  onVerified,
  onInvalidated,
}: {
  side: CompareSide;
  scene: MotionScene;
  label: string;
  buildKey: string;
  version: number;
  media: MotionMedia | undefined;
  visible: boolean;
  sync: CompareSync;
  onChange: () => void;
  acknowledgement?: {
    proposalId: string;
    candidateDigest: string;
    baseVersion: number;
    nextVersion: number;
    slotEpoch: number;
  };
  onVerified?: ((proof: AfterAcknowledgement) => void) | undefined;
  onInvalidated?: ((proposalId?: string, generation?: number) => void) | undefined;
}) {
  const expectedSlot = acknowledgement
    ? afterSlotKey(buildKey, version, acknowledgement.candidateDigest)
    : undefined;
  const stage = useMotionStage(scene, { buildKey, version, media, contentKey: expectedSlot });
  const { frame, playing, status } = stage.state;
  const ready = status === "ready";
  const { adapter } = stage;
  const seekRef = useRef(stage.seek);
  seekRef.current = stage.seek;
  const generationRef = useRef(stage.state.generation);
  generationRef.current = stage.state.generation;

  // Only the visible, requested, settled exact paint of this candidate's current load can verify.
  useEffect(() => {
    if (!acknowledgement) return;
    if (side !== "after" || !visible) {
      onInvalidated?.(acknowledgement.proposalId, generationRef.current);
      return;
    }
    const state = stage.state;
    if (expectedSlot === undefined || state.slotKey !== expectedSlot) {
      onInvalidated?.(acknowledgement.proposalId, state.generation);
      return;
    }
    const matches = afterSlotReady(state, {
      buildKey,
      version,
      slotKey: expectedSlot,
      targetFrame: sync.frame,
      durationFrames: scene.durationFrames,
    });
    if (matches) {
      onVerified?.({
        ...acknowledgement,
        buildKey,
        slotKey: expectedSlot,
        generation: state.generation,
        frame: state.frame,
        exact: true,
        visible: true,
      });
    } else {
      onInvalidated?.(acknowledgement.proposalId, state.generation);
    }
  }, [
    side,
    acknowledgement,
    visible,
    stage.state,
    buildKey,
    version,
    scene.durationFrames,
    expectedSlot,
    sync,
    onVerified,
    onInvalidated,
  ]);

  // Unmounting or replacing the candidate drops any acknowledgement from this slot.
  useEffect(() => {
    const proposalId = acknowledgement?.proposalId;
    if (!proposalId) return;
    return () => onInvalidated?.(proposalId, generationRef.current);
  }, [acknowledgement?.proposalId, onInvalidated]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a handle per adapter, once it has a picture
  useEffect(() => {
    if (!adapter || !ready) return;
    sync.register(side, {
      seek: (f) => seekRef.current(clampFrame(f, scene.durationFrames)),
      play: (range) => adapter.play(1, range, false),
      pause: () => adapter.pause(),
    });
    return () => sync.register(side, null);
  }, [adapter, ready, sync, side]);

  useEffect(() => {
    sync.report(side, {
      frame: stage.state.frame,
      playing,
      ready,
      exact: stage.state.exact,
      pending: stage.state.pending,
    });
    onChange();
  }, [
    sync,
    side,
    stage.state.frame,
    playing,
    ready,
    stage.state.exact,
    stage.state.pending,
    onChange,
  ]);

  return (
    <>
      <canvas
        key={stage.canvasKey}
        ref={stage.canvasRef}
        className={cx("mp-screen", "mc-layer", !visible && "mc-layer--hidden")}
        role="img"
        aria-label={`${label}, at ${formatTime(frame, scene.fps)}`}
        aria-hidden={!visible}
      />
      {visible && status === "loading" ? (
        <output className="mp-note">
          <span className="mp-note__dot" aria-hidden="true" />
          Loading {side === "after" ? "the preview" : "this version"}…
        </output>
      ) : null}
      {visible && status === "failed" ? (
        <div className="mp-fail" role="alert">
          <span className="mp-fail__title">This side can't play right now</span>
          <Button size="sm" onClick={stage.retry}>
            Retry
          </Button>
        </div>
      ) : null}
    </>
  );
}
