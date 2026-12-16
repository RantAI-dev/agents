import { cx } from "@rantai/ui";
import { type KeyboardEvent, useEffect, useRef, useState } from "react";
import type { MotionGeometry } from "./geometry";
import { type PinSpot, groupPins, pinSpot, stageToBox } from "./pins";
import type { ReviewPin } from "./reviewModel";

export interface MotionPinsProps {
  geometry: MotionGeometry;
  pins: readonly ReviewPin[];
  frame: number;
  /** The film box in CSS pixels; groups need it, positions use percentages without it. */
  size: { width: number; height: number } | null;
  activeId: string | null;
  onSelect: (id: string) => void;
}

interface Placed {
  pin: ReviewPin;
  spot: PinSpot;
  x: number;
  y: number;
}

/** Keeps a pin's tip on its point and its body inside the film near an edge. */
function tipStyle(at: { x: number; y: number }) {
  const right = at.x > 0.91;
  const below = at.y < 0.15;
  return {
    left: `${at.x * 100}%`,
    top: `${at.y * 100}%`,
    "--mr-dx": right ? "-94%" : "-8%",
    "--mr-dy": below ? "-5%" : "-95%",
  } as React.CSSProperties;
}

/** Comment pins over the film, following their layers; close pins collapse into one count. */
export function MotionPins({ geometry, pins, frame, size, activeId, onSelect }: MotionPinsProps) {
  const [openGroup, setOpenGroup] = useState<string | null>(null);
  const placed: Placed[] = [];
  for (const pin of pins) {
    const spot = pinSpot(geometry, pin.anchor, frame);
    if (!spot) continue;
    const px = size ? stageToBox(size, geometry.width, geometry.height, spot.at) : spot.at;
    placed.push({ pin, spot, ...px });
  }
  const groups = size ? groupPins(placed) : placed.map((p) => [p]);
  return (
    <div className="mr-pins">
      {groups.map((group) => {
        const [first] = group;
        if (!first) return null;
        if (group.length === 1) {
          const { pin, spot } = first;
          return (
            <button
              key={pin.id}
              type="button"
              className={cx(
                "mr-pin",
                pin.id === activeId && "mr-pin--active",
                pin.draft && "mr-pin--draft",
                !spot.current && !pin.draft && "mr-pin--quiet",
              )}
              style={tipStyle(spot.at)}
              aria-label={pin.draft ? "Your draft's pin" : pin.title}
              title={pin.title}
              onClick={() => onSelect(pin.id)}
            >
              {pin.label}
            </button>
          );
        }
        const key = group.map((p) => p.pin.id).join("|");
        return (
          <PinGroup
            key={key}
            group={group}
            open={openGroup === key}
            onToggle={(next) => setOpenGroup(next ? key : null)}
            onSelect={(id) => {
              setOpenGroup(null);
              onSelect(id);
            }}
          />
        );
      })}
    </div>
  );
}

function PinGroup({
  group,
  open,
  onToggle,
  onSelect,
}: {
  group: Placed[];
  open: boolean;
  onToggle: (open: boolean) => void;
  onSelect: (id: string) => void;
}) {
  const trigger = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const first = group[0] as Placed;
  const sorted = [...group].sort(
    (a, b) => a.pin.anchor.startFrame - b.pin.anchor.startFrame || a.pin.id.localeCompare(b.pin.id),
  );
  const label = `${group.length} comments here`;
  useEffect(() => {
    if (open) list.current?.querySelector("button")?.focus();
  }, [open]);
  const close = () => {
    onToggle(false);
    trigger.current?.focus();
  };
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key !== "Escape") return;
    e.stopPropagation();
    close();
  };
  return (
    <div className="mr-group" style={tipStyle(first.spot.at)}>
      <button
        ref={trigger}
        type="button"
        className="mr-pin mr-pin--count"
        aria-label={label}
        aria-expanded={open}
        title={label}
        onClick={() => onToggle(!open)}
      >
        {group.length}
      </button>
      {open ? (
        <ul ref={list} className="mr-group__list" aria-label={label} onKeyDown={onKeyDown}>
          {sorted.map(({ pin }) => (
            <li key={pin.id}>
              <button type="button" className="mr-group__item" onClick={() => onSelect(pin.id)}>
                <span className="mr-group__n" aria-hidden="true">
                  {pin.label}
                </span>
                <span className="mr-group__text">{pin.title}</span>
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
