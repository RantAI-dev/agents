import { cx } from "@rantai/ui";
import { type KeyboardEvent, type PointerEvent, useRef } from "react";
import type { FrameRange } from "./anchor";
import { formatTime } from "./playback";
import type { ReviewPin } from "./reviewModel";

export interface MotionMarkersProps {
  pins: readonly ReviewPin[];
  durationFrames: number;
  fps: number;
  activeId: string | null;
  /** The open draft's range, with a handle at each end. */
  draft: FrameRange | null;
  onSelect: (id: string) => void;
  onDraftBounds: (start: number, endExclusive: number) => void;
}

const pct = (frame: number, total: number) => `${(frame / Math.max(1, total)) * 100}%`;

/**
 * The strip under the scrubber: one marker per thread (select seeks to it), a band per range,
 * and the draft's range with two handles that drag, take the arrow keys, or follow I and O.
 */
export function MotionMarkers({
  pins,
  durationFrames,
  fps,
  activeId,
  draft,
  onSelect,
  onDraftBounds,
}: MotionMarkersProps) {
  const strip = useRef<HTMLDivElement>(null);
  const threads = pins.filter((p) => !p.draft);
  if (threads.length === 0 && !draft) return null;
  const frameAt = (clientX: number) => {
    const box = strip.current?.getBoundingClientRect();
    if (!box || box.width <= 0) return 0;
    return Math.round(((clientX - box.left) / box.width) * durationFrames);
  };
  return (
    <div ref={strip} className="mr-markers">
      {threads.map((p) =>
        p.anchor.endFrameExclusive > p.anchor.startFrame + 1 ? (
          <span
            key={`band:${p.id}`}
            className={cx("mr-band", p.id === activeId && "mr-band--active")}
            style={{
              left: pct(p.anchor.startFrame, durationFrames),
              width: pct(p.anchor.endFrameExclusive - p.anchor.startFrame, durationFrames),
            }}
          />
        ) : null,
      )}
      {threads.map((p) => (
        <button
          key={p.id}
          type="button"
          className={cx("mr-tick", p.id === activeId && "mr-tick--active")}
          style={{ left: pct(p.anchor.startFrame + 0.5, durationFrames) }}
          aria-label={p.title}
          title={p.title}
          onClick={() => onSelect(p.id)}
        >
          {p.label}
        </button>
      ))}
      {draft ? (
        <DraftRange
          range={draft}
          durationFrames={durationFrames}
          fps={fps}
          frameAt={frameAt}
          onBounds={onDraftBounds}
        />
      ) : null}
    </div>
  );
}

function DraftRange({
  range,
  durationFrames,
  fps,
  frameAt,
  onBounds,
}: {
  range: FrameRange;
  durationFrames: number;
  fps: number;
  frameAt: (clientX: number) => number;
  onBounds: (start: number, endExclusive: number) => void;
}) {
  const { start, endExclusive: end, reference } = range;
  const setStart = (f: number) => onBounds(Math.min(Math.max(0, f), reference), end);
  const setEnd = (f: number) =>
    onBounds(start, Math.max(reference + 1, Math.min(durationFrames, f)));
  const handle = (edge: "start" | "end") => {
    const value = edge === "start" ? start : end;
    const set = edge === "start" ? setStart : setEnd;
    const onKeyDown = (e: KeyboardEvent) => {
      const step = e.shiftKey ? fps : 1;
      const moves: Record<string, number> = {
        ArrowLeft: value - step,
        ArrowDown: value - step,
        ArrowRight: value + step,
        ArrowUp: value + step,
        Home: edge === "start" ? 0 : reference + 1,
        End: edge === "start" ? reference : durationFrames,
      };
      const to = moves[e.key];
      if (to === undefined) return;
      e.preventDefault();
      e.stopPropagation();
      set(to);
    };
    const onPointerDown = (e: PointerEvent<HTMLSpanElement>) => {
      e.currentTarget.setPointerCapture?.(e.pointerId);
      e.stopPropagation();
    };
    const onPointerMove = (e: PointerEvent<HTMLSpanElement>) => {
      if (e.currentTarget.hasPointerCapture?.(e.pointerId)) set(frameAt(e.clientX));
    };
    const label = edge === "start" ? "Range start" : "Range end";
    return (
      <span
        className={cx("mr-handle", `mr-handle--${edge}`)}
        style={{ left: pct(value, durationFrames) }}
        role="slider"
        tabIndex={0}
        aria-label={label}
        aria-valuemin={edge === "start" ? 0 : reference + 1}
        aria-valuemax={edge === "start" ? reference : durationFrames}
        aria-valuenow={value}
        aria-valuetext={`${formatTime(value, fps)}, frame ${value}${edge === "end" ? ", not included" : ""}`}
        onKeyDown={onKeyDown}
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
      />
    );
  };
  return (
    <>
      <span
        className="mr-band mr-band--draft"
        style={{ left: pct(start, durationFrames), width: pct(end - start, durationFrames) }}
      />
      {end > start + 1 ? (
        <>
          {handle("start")}
          {handle("end")}
        </>
      ) : null}
    </>
  );
}
