import { Button, SelectMenu, cx } from "@rantai/ui";
import {
  type KeyboardEvent,
  type PointerEvent,
  type Ref,
  useEffect,
  useId,
  useRef,
  useState,
} from "react";
import { CanvasGlyph, type CanvasGlyphName } from "../canvasGlyphs";
import "./motionPlayer.css";
import "./motionReview.css";
import { MotionMarkers } from "./MotionMarkers";
import { MotionPins } from "./MotionPins";
import { MotionProofFallback } from "./MotionProofFallback";
import { startEngine } from "./engine";
import { type Capture, capturePin } from "./pins";
import { SPEEDS, clampFrame, formatTime, keyAction, reviewKeyAction, stepFrame } from "./playback";
import { type MotionScene, shotAt } from "./scene";
import { motionTelemetry, nowMs } from "./telemetry";
import type { MotionReview } from "./useMotionReview";
import {
  type MotionMedia,
  overlaysAllowed,
  ratioStyle,
  screenStyle,
  useMotionStage,
} from "./useMotionStage";
import type { FailureCode } from "./workerProtocol";

export interface MotionPlayerProps {
  scene: MotionScene;
  title: string;
  /** Identifies the build the picture belongs to; a new key loads it in place. */
  buildKey: string;
  version: number;
  media?: MotionMedia | undefined;
  /** Review on this version: pins, markers, the C key and click-to-pin. */
  review?: MotionReview | undefined;
  /** When the film was opened, for the first-preview and seek timings. */
  opening?: { at: number | null } | undefined;
  /** The player region, for returning focus to the film. */
  sectionRef?: Ref<HTMLElement> | undefined;
  /** Saved-build engine fingerprint for proof fallback verification when engines differ. */
  savedEngineFingerprint?: string | null | undefined;
  /** False in a hidden tab: the proof fallback must not load or bind a frame. */
  active?: boolean | undefined;
}

function ToolButton({
  glyph,
  label,
  shortcut,
  onClick,
  pressed,
  disabled,
}: {
  glyph: CanvasGlyphName;
  label: string;
  shortcut?: string;
  onClick: () => void;
  pressed?: boolean;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      className="mp-btn"
      aria-label={label}
      aria-pressed={pressed}
      title={shortcut ? `${label} (${shortcut})` : label}
      disabled={disabled}
      onClick={onClick}
    >
      <CanvasGlyph name={glyph} size={17} />
    </button>
  );
}

/** Keys the focused element already uses for itself, so the player leaves them alone. */
function ownsKey(target: EventTarget, key: string, shift: boolean): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.closest("input:not([type=range]), textarea, select, [role=listbox], [role=menu]")) {
    return true;
  }
  if (target instanceof HTMLInputElement) return key === " " ? false : !shift;
  return key === " " && target instanceof HTMLButtonElement;
}

const FAILURE_COPY: Record<FailureCode, string> = {
  engine_unavailable: "The film player couldn't start in this browser.",
  font_unavailable: "The film's fonts didn't load.",
  asset_unavailable: "An image in this film didn't load.",
  paint_failed: "This frame couldn't be drawn.",
};

/**
 * The player stopped: why, and a retry. Nothing else draws in its place, and no comment can be
 * pinned until the engine presents a frame again, so the copy promises neither.
 */
export function PlayerFailure({
  reason,
  reviewing,
  onRetry,
}: {
  reason: FailureCode;
  reviewing: boolean;
  onRetry: () => void;
}) {
  return (
    <div className="mp-fail" role="alert">
      <span className="mp-fail__title">This film can't play right now</span>
      <span className="mp-fail__body">
        {FAILURE_COPY[reason]}
        {reviewing ? " New comments need the player; threads stay readable." : ""}
      </span>
      <Button size="sm" onClick={onRetry}>
        Retry
      </Button>
    </div>
  );
}

/**
 * A frame-clocked film player. It starts paused on frame 0, draws only with the motion engine, and
 * every control works by keyboard or a single tap.
 */
export function MotionPlayer({
  scene,
  title,
  buildKey,
  version,
  media,
  review,
  opening,
  sectionRef,
  savedEngineFingerprint,
  active = true,
}: MotionPlayerProps) {
  const stage = useMotionStage(scene, { buildKey, version, media, opening });
  const [rate, setRate] = useState(1);
  const [loop, setLoop] = useState(false);
  const { frame, playing, status } = stage.state;
  const total = scene.durationFrames;
  const last = total - 1;
  const ready = status === "ready";
  const shot = shotAt(scene, frame);
  const time = formatTime(frame, scene.fps);
  const reviewHere = review && review.version === version ? review : undefined;
  const r = reviewHere?.geometry ? reviewHere : null;
  const range = r?.loopRange ?? null;
  const draft = r?.draft && !r.dismissed && r.draft.version === version ? r.draft : null;
  const frameBox = useRef<HTMLDivElement>(null);
  const size = useBoxSize(frameBox);
  const describedBy = useId();
  const ran = useRef(0);
  const pinAsked = useRef<number | null>(null);
  const pinFrames = useRef<number[]>([]);
  const draftPin = r?.pins.some((p) => p.draft) ?? false;
  const draftOpen = draft !== null;
  const overlays = overlaysAllowed(stage.state, buildKey, version);
  // `pin_visible`: from the confirmed pause to the rendered pin's actual visible paint.
  useEffect(() => {
    const asked = pinAsked.current;
    if (!draftOpen) {
      pinAsked.current = null;
      return;
    }
    // The overlay must be allowed for this settled exact frame, not merely present in the store.
    if (asked === null || !draftPin || !overlays) return;
    pinAsked.current = null;
    const first = requestAnimationFrame(() => {
      const second = requestAnimationFrame(() => {
        pinFrames.current = pinFrames.current.filter((h) => h !== second);
        motionTelemetry().pinVisible(nowMs() - asked);
      });
      pinFrames.current.push(second);
    });
    pinFrames.current.push(first);
    return () => {
      for (const handle of pinFrames.current) cancelAnimationFrame(handle);
      pinFrames.current = [];
    };
  }, [draftPin, draftOpen, overlays]);

  const freeze = () => {
    const shown = ready ? stage.freeze() : null;
    return shown ? { version, buildKey, frame: shown.frame } : null;
  };
  useEffect(() => {
    r?.bindFreeze(freeze);
    return () => r?.bindFreeze(null);
  });
  const bindUnavailable = reviewHere?.bindPlayerUnavailable;
  useEffect(() => {
    if (!bindUnavailable) return;
    bindUnavailable(status === "failed");
    return () => bindUnavailable(false);
  }, [bindUnavailable, status]);
  const command = r?.command ?? null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs once per command, when its version is ready
  useEffect(() => {
    if (!command || command.nonce === ran.current || command.version !== version || !ready) return;
    ran.current = command.nonce;
    stage.adapter?.pause();
    if (command.kind === "seek") stage.seek(command.frame);
    if (command.kind === "range") {
      stage.seek(command.range.start);
      stage.adapter?.play(rate, command.range, true);
    }
  }, [command, version, ready]);

  const seek = (to: number) => {
    stage.adapter?.pause();
    stage.seek(clampFrame(to, total));
  };
  /** The frame the person just paused on; pin-visible timing starts at confirmation. */
  const confirmFreeze = () => {
    const shown = ready ? stage.freeze() : null;
    if (shown) pinAsked.current = nowMs();
    return shown;
  };
  const confirmFrozen = () => {
    const shown = confirmFreeze();
    return shown ? { version, buildKey, frame: shown.frame } : null;
  };
  const toggle = () => {
    if (!stage.adapter || !ready) return;
    if (playing) stage.adapter.pause();
    else stage.adapter.play(rate, range, loop || range !== null);
  };
  const restart = (nextRate: number, nextLoop: boolean) => {
    if (playing) stage.adapter?.play(nextRate, range, nextLoop || range !== null);
  };

  const reviewKey = (e: KeyboardEvent<HTMLElement>): boolean => {
    if (!r) return false;
    const onFilm = e.target instanceof HTMLCanvasElement;
    const action = reviewKeyAction(e.key, { onFilm, draftOpen: draft !== null });
    if (action === "escape") return r.onEscape();
    if (action === "compose") r.compose(confirmFrozen());
    else if (action) r.mark(action, frame);
    return action !== null;
  };

  // Object pins only on the settled frame: the newest request's own exact paint, never a picture
  // that a pending paint is about to replace.
  const onPointerDown = (e: PointerEvent<HTMLCanvasElement>) => {
    const geometry = r?.geometry;
    if (!r || !geometry?.objects || e.button !== 0) return;
    const { left, top, width, height } = e.currentTarget.getBoundingClientRect();
    const box = { left, top, width, height };
    const { clientX, clientY } = e;
    const shown = confirmFreeze();
    const at = (frame: number) => ({ version, buildKey, frame });
    // With the inspector open a click picks the topmost layer to edit instead of starting a pin.
    const route = (c: Capture) => {
      if (!r.editor.open) r.capture(c);
      else if (c.kind === "captured" && c.hits[0]) r.editor.select(c.hits[0].layerId);
    };
    if (shown || !ready) {
      route(capturePin(geometry, shown && at(shown.frame), box, clientX, clientY));
      return;
    }
    // A paint is pending (the pause's own repaint or a seek): the click waits for exactly that
    // picture and is dropped, visibly, if anything newer overtakes it.
    void stage.whenSettled().then((settled) => {
      if (settled) pinAsked.current = nowMs();
      route(capturePin(geometry, settled && at(settled.frame), box, clientX, clientY));
    });
  };

  const retry = () => {
    startEngine(true);
    stage.retry();
  };

  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.ctrlKey || e.altKey || e.metaKey || ownsKey(e.target, e.key, e.shiftKey)) return;
    if (reviewKey(e)) {
      e.preventDefault();
      return;
    }
    const action = keyAction(e.key, e.shiftKey);
    if (!action) return;
    e.preventDefault();
    if (action.kind === "toggle") toggle();
    else if (action.kind === "edge") seek(action.end ? last : 0);
    else seek(stepFrame(frame, action.delta * (action.seconds ? scene.fps : 1), total));
  };

  const ended = !playing && frame === last;
  return (
    <section
      ref={sectionRef}
      className="mp"
      style={ratioStyle(scene)}
      aria-label={`${title} player`}
      // biome-ignore lint/a11y/noNoninteractiveTabindex: the player takes Space and the arrow keys when focused (spec section 4)
      tabIndex={0}
      onKeyDown={onKeyDown}
      data-status={status}
    >
      <div className="mp-stage">
        <div
          ref={frameBox}
          className="mp-frame"
          style={{ ...screenStyle(scene), ...(status === "failed" ? { display: "none" } : null) }}
        >
          <canvas
            key={stage.canvasKey}
            ref={stage.canvasRef}
            className={cx(
              "mp-screen",
              r && "mp-screen--review",
              r?.relocating && "mp-screen--pick",
            )}
            {...(r && r.geometry?.objects !== false && (r.switches.review || r.editor.open)
              ? {
                  tabIndex: 0,
                  role: "button",
                  "aria-label": "Pause to comment on an object, or press Enter to choose a layer",
                  "aria-describedby": describedBy,
                  onPointerDown,
                }
              : { role: "img", "aria-label": `${title}, ${shot?.name ?? "film"} at ${time}` })}
          />
          {r?.geometry && overlays && (r.pinsOn || draft) ? (
            <MotionPins
              geometry={r.geometry}
              pins={r.pinsOn ? r.pins : r.pins.filter((p) => p.draft)}
              frame={frame}
              size={size}
              activeId={r.activeId}
              onSelect={(id) => (id.startsWith("draft:") ? r.resume() : r.select(id))}
            />
          ) : null}
        </div>
        {r ? (
          <span id={describedBy} className="sr-only">
            {`${title}, ${shot?.name ?? "film"} at ${time}, frame ${frame}.`}
          </span>
        ) : null}
        {status === "loading" ? (
          <output className="mp-note">
            <span className="mp-note__dot" aria-hidden="true" />
            Loading film…
          </output>
        ) : status === "failed" ? (
          media?.frameProof ? (
            <MotionProofFallback
              key={`${version}:${buildKey}`}
              scene={scene}
              version={version}
              buildKey={buildKey}
              media={media}
              savedEngineFingerprint={savedEngineFingerprint}
              active={active}
              review={reviewHere}
              initialFrame={frame}
              failureTitle="This film can't play right now"
              failureBody={`${FAILURE_COPY[stage.state.reason ?? "paint_failed"]}${r !== null ? " New comments need the player; threads stay readable." : ""}`}
              onRetry={retry}
            />
          ) : (
            <PlayerFailure
              reason={stage.state.reason ?? "paint_failed"}
              reviewing={r !== null}
              onRetry={retry}
            />
          )
        ) : null}
      </div>
      <div className="mp-controls">
        <fieldset className="mp-bar">
          <legend className="sr-only">Playback</legend>
          <ToolButton
            glyph={playing ? "pause" : "play"}
            label={playing ? "Pause" : ended ? "Replay" : "Play"}
            shortcut="Space"
            onClick={toggle}
            disabled={!ready}
          />
          <span className="mp-sec">
            <ToolButton
              glyph="second-back"
              label="Back 1 second"
              shortcut="Shift+Left"
              onClick={() => seek(frame - scene.fps)}
              disabled={!ready || frame === 0}
            />
          </span>
          <ToolButton
            glyph="frame-back"
            label="Previous frame"
            shortcut="Left"
            onClick={() => seek(frame - 1)}
            disabled={!ready || frame === 0}
          />
          <ToolButton
            glyph="frame-next"
            label="Next frame"
            shortcut="Right"
            onClick={() => seek(frame + 1)}
            disabled={!ready || frame === last}
          />
          <span className="mp-sec">
            <ToolButton
              glyph="second-next"
              label="Forward 1 second"
              shortcut="Shift+Right"
              onClick={() => seek(frame + scene.fps)}
              disabled={!ready || frame === last}
            />
          </span>
          <span className="mp-time rai-mono">
            {time}
            <span className="mp-time__total"> / {formatTime(total, scene.fps)}</span>
            <span className="mp-time__frame"> · f{frame}</span>
          </span>
          <span className="mp-grow" />
          <SelectMenu
            ariaLabel="Playback speed"
            className="mp-speed"
            variant="inline"
            align="end"
            value={String(rate)}
            options={SPEEDS.map((s) => ({ value: String(s), label: `${s}×` }))}
            onChange={(v) => {
              const next = Number(v);
              setRate(next);
              restart(next, loop);
            }}
          />
          {r ? (
            <ToolButton
              glyph="pin"
              label="Show comment pins"
              pressed={r.pinsOn}
              onClick={r.togglePins}
            />
          ) : null}
          {range ? (
            <ToolButton
              glyph="loop"
              label="Exit range loop"
              shortcut="Esc"
              pressed
              onClick={() => r?.exitRange()}
            />
          ) : (
            <ToolButton
              glyph="loop"
              label="Loop"
              pressed={loop}
              onClick={() => {
                setLoop(!loop);
                restart(rate, !loop);
              }}
            />
          )}
        </fieldset>
        <input
          type="range"
          className="mp-scrub"
          min={0}
          max={last}
          step={1}
          value={frame}
          disabled={!ready}
          aria-label="Frame"
          aria-valuetext={`${shot?.name ?? ""}, ${time}, frame ${frame} of ${last}`}
          onPointerDown={() => stage.adapter?.pause()}
          onChange={(e) => seek(Number(e.target.value))}
        />
        {r ? (
          <MotionMarkers
            pins={r.pins}
            durationFrames={total}
            fps={scene.fps}
            activeId={r.activeId}
            draft={draft ? draft.range : null}
            onSelect={(id) => (id.startsWith("draft:") ? r.resume() : r.select(id))}
            onDraftBounds={r.setBounds}
          />
        ) : null}
        <ol className="mp-shots" aria-label="Shots">
          {scene.scenes.map((s) => {
            const current = shot?.id === s.id;
            return (
              <li key={s.id} style={{ flexGrow: s.durationFrames }}>
                <button
                  type="button"
                  className={cx("mp-shot", current && "mp-shot--current")}
                  aria-current={current ? "step" : undefined}
                  disabled={!ready}
                  onClick={() => seek(s.startFrame)}
                >
                  <span className="mp-shot__name">{s.name}</span>
                  <span className="mp-shot__at rai-mono">
                    {formatTime(s.startFrame, scene.fps)}
                  </span>
                </button>
              </li>
            );
          })}
        </ol>
      </div>
    </section>
  );
}

/** The CSS size of an element, kept current through resizes. */
function useBoxSize(ref: React.RefObject<HTMLElement | null>) {
  const [size, setSize] = useState<{ width: number; height: number } | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (!el || typeof ResizeObserver === "undefined") return;
    const measure = () => setSize({ width: el.clientWidth, height: el.clientHeight });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [ref]);
  return size;
}
