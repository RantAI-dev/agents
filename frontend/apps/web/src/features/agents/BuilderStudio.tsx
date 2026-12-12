import { Button, Icon } from "@rantai/ui";
import { type FormEvent, useState } from "react";
import { ChangeList } from "./EditorSidePanel";
import { BUILDER_STEPS, STARTER_TEMPLATES, type StarterTemplate } from "./agentDraft";
import type { DraftChange } from "./buildRequest";

export interface BuilderLine {
  id: number;
  from: "builder" | "user";
  text: string;
  changes?: DraftChange[];
}

const STEP_LABELS: Record<string, string> = {
  purpose: "Purpose",
  length: "Answers",
  sources: "Sources",
};

export interface BuilderStudioProps {
  lines: readonly BuilderLine[];
  /** Index into BUILDER_STEPS; past the end means the guided questions are done. */
  step: number;
  thinking: boolean;
  onPick: (chip: string) => void;
  onAsk: (text: string) => void;
  onTemplate: (template: StarterTemplate) => void;
}

/** The "Build with AI" workspace: guided progress, the conversation and a composer dock. */
export function BuilderStudio({
  lines,
  step,
  thinking,
  onPick,
  onAsk,
  onTemplate,
}: BuilderStudioProps) {
  const [input, setInput] = useState("");
  const current = BUILDER_STEPS[step];
  const total = BUILDER_STEPS.length;

  const send = () => {
    if (!input.trim() || thinking) return;
    onAsk(input);
    setInput("");
  };
  const submit = (e: FormEvent) => {
    e.preventDefault();
    send();
  };

  return (
    <div className="acr-studio">
      <div className="acr-studio__head">
        <span className="acr-studio__kicker">
          <Icon name="sparkle" size={13} />
          Guided setup
        </span>
        <ol className="acr-steps" aria-label="Setup progress">
          {BUILDER_STEPS.map((s, i) => {
            const state = i < step ? "done" : i === step ? "current" : "todo";
            return (
              <li
                key={s.id}
                className={`acr-steps__item acr-steps__item--${state}`}
                aria-current={state === "current" ? "step" : undefined}
              >
                <span className="acr-steps__bar" aria-hidden="true" />
                <span className="acr-steps__label">{STEP_LABELS[s.id] ?? s.id}</span>
              </li>
            );
          })}
        </ol>
        <span className="acr-studio__count">
          {current ? `Step ${step + 1} of ${total}` : "Draft ready"}
        </span>
      </div>

      <ol className="acr-stream" aria-label="Builder conversation" aria-live="polite">
        {lines.map((line) =>
          line.from === "user" ? (
            <li key={line.id} className="acr-msg acr-msg--user">
              <p className="acr-msg__text">{line.text}</p>
            </li>
          ) : (
            <li key={line.id} className="acr-msg acr-msg--builder">
              <span className="acr-msg__avatar" aria-hidden="true">
                <Icon name="sparkle" size={13} />
              </span>
              <div className="acr-msg__body">
                {line.changes && line.changes.length > 0 ? (
                  <ChangeList changes={line.changes} />
                ) : null}
                <p className="acr-msg__text">{line.text}</p>
              </div>
            </li>
          ),
        )}
        {thinking ? (
          <li className="acr-msg acr-msg--builder acr-msg--thinking">
            <span className="acr-msg__avatar" aria-hidden="true">
              <Icon name="sparkle" size={13} />
            </span>
            <span className="acr-typing">
              Drafting
              <span className="acr-typing__dots" aria-hidden="true">
                <span />
                <span />
                <span />
              </span>
            </span>
          </li>
        ) : null}
      </ol>

      <div className="acr-dock">
        {current ? (
          <fieldset className="acr-quick" aria-label="Quick answers">
            <legend className="sr-only">Quick answers</legend>
            {current.chips.map((c) => (
              <button
                key={c}
                type="button"
                className="acr-quick__chip"
                disabled={thinking}
                onClick={() => onPick(c)}
              >
                {c}
              </button>
            ))}
          </fieldset>
        ) : null}
        {step === 0 ? (
          <fieldset className="acr-quick">
            <legend className="acr-quick__legend">Or start from a template</legend>
            {STARTER_TEMPLATES.map((t) => (
              <button
                key={t.id}
                type="button"
                className="acr-quick__chip"
                title={t.hint}
                disabled={thinking}
                onClick={() => onTemplate(t)}
              >
                {t.label}
              </button>
            ))}
          </fieldset>
        ) : null}
        <form className="acr-composer" onSubmit={submit}>
          <textarea
            className="acr-composer__input"
            rows={2}
            value={input}
            onChange={(e) => setInput(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                e.preventDefault();
                send();
              }
            }}
            placeholder={current ? "Or type your own answer" : "Describe a change"}
            aria-label="Message the builder"
          />
          <div className="acr-composer__bar">
            <span className="acr-composer__hint">
              <kbd className="rai-kbd">Enter</kbd> to send
            </span>
            <Button
              type="submit"
              variant="primary"
              size="sm"
              iconOnly
              aria-label="Send"
              disabled={!input.trim() || thinking}
              icon={<Icon name="arrow-up" size={15} />}
            />
          </div>
        </form>
      </div>
    </div>
  );
}
