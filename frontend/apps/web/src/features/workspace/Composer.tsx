import { Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { ModelPicker } from "./ModelPicker";
import { incognitoCopy } from "./incognito";
import { AgentBand } from "./scene/AgentBand";

export interface ComposerProps {
  incognito: boolean;
  firstName: string;
  model: string;
  onModelChange: (id: string) => void;
  onSend?: (text: string) => void;
  /** Docked under a live thread: no greeting or suggestions. */
  docked?: boolean;
  /** Blocks sending while a response is still streaming. */
  busy?: boolean;
}

const SUGGESTIONS = [
  { icon: "zap", label: "Start a task" },
  { icon: "doc", label: "Summarize content" },
  { icon: "sparkle", label: "Brainstorm ideas" },
] as const;

export function Composer({
  incognito,
  firstName,
  model,
  onModelChange,
  onSend,
  docked = false,
  busy = false,
}: ComposerProps) {
  const [text, setText] = useState("");
  const copy = incognitoCopy(incognito, firstName);
  const canSend = text.trim().length > 0 && !busy;

  const send = () => {
    if (!canSend) return;
    onSend?.(text.trim());
    setText("");
  };

  return (
    <div className={cx("home", incognito && "home--incognito", docked && "home--docked")}>
      {docked || incognito ? null : <AgentBand className="home__band" />}
      {incognito && !docked ? (
        <span className="incog-banner">
          <Icon name="ghost" size={14} />
          Incognito
        </span>
      ) : null}
      {docked ? null : <h1 className="home__greeting">{copy.greeting}</h1>}

      <div className="composer-wrap">
        <form
          className="composer"
          aria-label={incognito ? "Incognito message" : "Message"}
          onSubmit={(event) => {
            event.preventDefault();
            send();
          }}
        >
          <div className="composer__ctx">
            <span className="composer__agent">
              <span className="composer__agent-tile" aria-hidden="true">
                <Icon name="bot" size={12} />
              </span>
              Auto
            </span>
            {copy.note ? (
              <span className="composer__note" role="note">
                <Icon name="ghost" size={13} />
                {copy.note}
              </span>
            ) : (
              <span className="composer__meta">No project</span>
            )}
          </div>
          <div className="composer__body">
            <textarea
              className="composer__input"
              aria-label="Message"
              placeholder={copy.placeholder}
              rows={2}
              value={text}
              onChange={(event) => setText(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault();
                  send();
                }
              }}
            />
            <div className="composer__bar">
              <button type="button" className="composer__tool" aria-label="Attach files">
                <Icon name="plus" size={16} />
              </button>
              <button type="button" className="composer__tool" aria-label="Search the web">
                <Icon name="globe" size={16} />
              </button>
              <span className="composer__spacer" />
              <ModelPicker value={model} onChange={onModelChange} />
              <button
                type="submit"
                className="composer__send"
                aria-label="Send"
                disabled={!canSend}
              >
                <Icon name="arrow-up" size={16} />
              </button>
            </div>
          </div>
        </form>

        {incognito || docked ? null : (
          <div className="sugg">
            {SUGGESTIONS.map((s) => (
              <button
                key={s.label}
                type="button"
                className="sugg__chip"
                onClick={() => setText(`${s.label}: `)}
              >
                <Icon name={s.icon} size={14} />
                {s.label}
              </button>
            ))}
          </div>
        )}
        <p className="hints">
          <kbd>Enter</kbd> send <span aria-hidden="true">·</span> <kbd>Shift+Enter</kbd> new line
        </p>
      </div>
    </div>
  );
}
