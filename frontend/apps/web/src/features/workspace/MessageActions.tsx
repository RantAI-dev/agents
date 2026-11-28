import { Icon } from "@rantai/ui";
import { useEffect, useState } from "react";
import { copyText } from "./MarkdownBody";
import { Glyph } from "./glyphs";

export interface MessageActionsProps {
  /** The assistant's raw Markdown, copied verbatim. */
  markdown: string;
  /** Re-runs the prompt that produced this answer; hidden when absent. */
  onRetry?: (() => void) | undefined;
}

/** Copy / Retry under a finished assistant turn. */
export function MessageActions({ markdown, onRetry }: MessageActionsProps) {
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    if (!copied) return;
    const t = setTimeout(() => setCopied(false), 1600);
    return () => clearTimeout(t);
  }, [copied]);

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
    </div>
  );
}
