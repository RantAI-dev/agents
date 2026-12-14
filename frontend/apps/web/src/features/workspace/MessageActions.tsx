import { Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import { ScoreButtons } from "./AnswerScore";
import { copyText } from "./MarkdownBody";
import type { Score } from "./answerScores";
import { Glyph } from "./glyphs";
import { type PrismBlock, findPrismBlock } from "./openInPrism";

export interface MessageActionsProps {
  /** The assistant's raw Markdown, copied verbatim. */
  markdown: string;
  /** Re-runs the prompt that produced this answer; hidden when absent. */
  onRetry?: (() => void) | undefined;
  /** Saves the answer's first html/svg/mermaid block as a prism; shown only when one exists. */
  onSaveAsPrism?: ((block: PrismBlock) => unknown) | undefined;
  /** Where to look for that block; the answer without its artifact cards. */
  prismSource?: string | undefined;
  score?: Score | undefined;
  /** Says whether the answer helped; absent when it cannot be scored. */
  onScore?: ((score: Score) => void) | undefined;
}

/** Copy / Retry / Open in Prism under a finished assistant turn. */
export function MessageActions({
  markdown,
  onRetry,
  onSaveAsPrism,
  prismSource,
  score = null,
  onScore,
}: MessageActionsProps) {
  const [copied, setCopied] = useState(false);
  const [opening, setOpening] = useState<"idle" | "busy" | "failed">("idle");
  const block = onSaveAsPrism ? findPrismBlock(prismSource ?? markdown) : null;
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);

  const openBlock = async () => {
    if (!block || !onSaveAsPrism) return;
    setOpening("busy");
    try {
      await onSaveAsPrism(block);
      setOpening("idle");
    } catch {
      setOpening("failed");
    }
  };

  return (
    <div className="msg__actions">
      <button
        type="button"
        className="msg__action"
        aria-label={copied ? "Copied" : "Copy message"}
        onClick={() => void copyText(markdown).then(setCopied)}
      >
        <Icon name={copied ? "check" : "copy"} size={14} />
        <span>{copied ? "Copied" : "Copy"}</span>
      </button>
      {onRetry ? (
        <button type="button" className="msg__action" aria-label="Retry" onClick={onRetry}>
          <Glyph name="refresh" size={14} />
          <span>Retry</span>
        </button>
      ) : null}
      {block && onSaveAsPrism ? (
        <button
          type="button"
          className="msg__action"
          aria-label="Open in Prism"
          disabled={opening === "busy"}
          onClick={() => void openBlock()}
        >
          <Icon name={opening === "failed" ? "alert" : "prism"} size={14} />
          <span>
            {opening === "failed" ? "Couldn't open in Prism. Try again" : "Open in Prism"}
          </span>
        </button>
      ) : null}
      {onScore ? <ScoreButtons score={score} onScore={onScore} /> : null}
    </div>
  );
}
