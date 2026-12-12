import { cx } from "@rantai/ui";
import { SCORE_REASONS, type Score } from "./answerScores";
import { Glyph } from "./glyphs";
import "./answerScore.css";

export interface AnswerScoreProps {
  score: Score;
  /** The last change was not saved. */
  failed?: boolean | undefined;
  /** `null` takes the score back. */
  onScore: (score: Score) => void;
}

/** The pair of buttons beside Copy and Retry; pressing the chosen one again takes it back. */
export function ScoreButtons({ score, onScore }: Omit<AnswerScoreProps, "failed">) {
  const button = (helpful: boolean) => {
    const on = score?.helpful === helpful;
    return (
      <button
        type="button"
        className={cx("msg__action", on && "msg__action--on")}
        aria-pressed={on}
        onClick={() => onScore(on ? null : { helpful })}
      >
        <Glyph
          name={helpful ? "thumb-up" : "thumb-down"}
          size={14}
          fill={on ? "currentColor" : "none"}
        />
        <span>{helpful ? "Helpful" : "Not helpful"}</span>
      </button>
    );
  };
  return (
    <span className="msg__score">
      {button(true)}
      {button(false)}
    </span>
  );
}

/** Below the buttons: why it did not help, if the person wants to say, or that nothing was saved. */
export function ScoreReasons({ score, failed, onScore }: AnswerScoreProps) {
  return (
    <>
      {score && !score.helpful ? (
        <fieldset className="score-why">
          <legend>What was wrong?</legend>
          {SCORE_REASONS.map(({ id, label }) => {
            const on = score.reason === id;
            return (
              <button
                key={id}
                type="button"
                className="score-why__opt"
                aria-pressed={on}
                onClick={() => onScore(on ? { helpful: false } : { helpful: false, reason: id })}
              >
                {label}
              </button>
            );
          })}
        </fieldset>
      ) : null}
      {failed ? (
        <p className="score-failed" role="alert">
          Your rating wasn't saved. Try again.
        </p>
      ) : null}
    </>
  );
}
