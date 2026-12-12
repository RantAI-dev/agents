import { Icon, PixelAgentTile, type PixelGlyph } from "@rantai/ui";
import { useRef, useState } from "react";
import { focusOpener, useDismiss } from "./ComposerContext";
import "./answeredBy.css";

export interface AnsweredByProps {
  name: string;
  glyph: PixelGlyph;
  photo?: string | null | undefined;
  /** Asks the same question to another agent; absent when the person named this one. */
  onSwitch?: (() => void) | undefined;
  /** Whether the person turned this agent off; `undefined` when it has no such switch. */
  off?: boolean | undefined;
  /** The last change was not saved. */
  offFailed?: boolean | undefined;
  onSetOff?: ((off: boolean) => void) | undefined;
}

/** "Answered by …" above an answer; the name opens what can be done about that agent. */
export function AnsweredBy({
  name,
  glyph,
  photo,
  onSwitch,
  off,
  offFailed,
  onSetOff,
}: AnsweredByProps) {
  const [open, setOpen] = useState(false);
  const rootRef = useRef<HTMLSpanElement>(null);
  useDismiss(rootRef, open, () => setOpen(false));
  const offers = onSwitch !== undefined || (off !== undefined && onSetOff !== undefined);
  const act = (run: () => void) => () => {
    setOpen(false);
    focusOpener(rootRef.current);
    run();
  };

  return (
    <span className="msg__by" ref={rootRef}>
      <PixelAgentTile glyph={glyph} src={photo} size="sm" />
      <span>
        Answered by{" "}
        {offers ? (
          <button
            type="button"
            className="by-name"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
          >
            <b>{name}</b>
            <Icon name="chevron-down" size={12} />
          </button>
        ) : (
          <b>{name}</b>
        )}
      </span>
      {offFailed ? (
        <span className="by-off" role="alert">
          Not changed. Try again.
        </span>
      ) : off ? (
        <span className="by-off">Off for you</span>
      ) : null}
      {open ? (
        <span className="by-menu">
          {onSwitch ? (
            <button type="button" className="by-menu__opt" onClick={act(onSwitch)}>
              Ask another agent
            </button>
          ) : null}
          {off !== undefined && onSetOff ? (
            <button type="button" className="by-menu__opt" onClick={act(() => onSetOff(!off))}>
              {off ? "Turn on for me" : "Turn off for me"}
              <small>
                {off
                  ? "Back in your agent menu, and Auto can pick it."
                  : "Leaves your agent menu, and Auto skips it."}
              </small>
            </button>
          ) : null}
        </span>
      ) : null}
    </span>
  );
}
