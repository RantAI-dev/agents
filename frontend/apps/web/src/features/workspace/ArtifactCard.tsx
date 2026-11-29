import { Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { CanvasGlyph, KIND_GLYPHS } from "../prisms/canvasGlyphs";
import "./artifactCard.css";
import { CodeBlock } from "./MarkdownBody";
import { type ParsedArtifact, artifactSubtitle } from "./artifacts";

export interface ArtifactCardState {
  /** The exact Prism version this card saved; null until saved. */
  version: number | null;
  saving: boolean;
  failed: boolean;
  /** Open in the canvas right now. */
  active: boolean;
}

export const IDLE_CARD: ArtifactCardState = {
  version: null,
  saving: false,
  failed: false,
  active: false,
};

export interface ArtifactCardProps {
  artifact: ParsedArtifact;
  state?: ArtifactCardState | undefined;
  /** Opens the artifact in the canvas; without it (Incognito) the card expands its source. */
  onOpen?: (() => void) | undefined;
}

function status(artifact: ParsedArtifact, state: ArtifactCardState, saveable: boolean) {
  if (artifact.streaming) {
    return (
      <span className="art-card__live">
        <span className="art-card__pulse" aria-hidden="true" />
        Writing…
      </span>
    );
  }
  if (state.saving) return <span className="art-card__meta">Saving…</span>;
  if (state.failed)
    return <span className="art-card__meta art-card__meta--warn">Not saved · Retry</span>;
  if (state.version !== null) {
    return (
      <span className="art-card__ver rai-mono" title={`Saved as version ${state.version}`}>
        v{state.version}
      </span>
    );
  }
  return saveable ? null : <span className="art-card__meta">Not saved</span>;
}

/** A Claude-style inline card standing in for an artifact inside the assistant's answer. */
export function ArtifactCard({ artifact, state = IDLE_CARD, onOpen }: ArtifactCardProps) {
  const [expanded, setExpanded] = useState(false);
  const subtitle = artifactSubtitle(artifact.kind, artifact.language);
  const lines = artifact.body ? artifact.body.split("\n").length : 0;
  const click = onOpen ?? (() => setExpanded((v) => !v));
  return (
    <div className={cx("art-card-wrap", expanded && "is-expanded")}>
      <button
        type="button"
        className={cx(
          "art-card",
          state.active && "is-active",
          artifact.streaming && "is-streaming",
        )}
        aria-pressed={onOpen ? state.active : expanded}
        aria-label={`${artifact.title}, ${subtitle}${state.version !== null ? `, version ${state.version}` : ""}. ${onOpen ? "Open in canvas" : "Show source"}`}
        data-kind={artifact.kind}
        onClick={click}
      >
        <span className="art-card__tile" aria-hidden="true">
          <CanvasGlyph name={KIND_GLYPHS[artifact.kind]} size={18} />
        </span>
        <span className="art-card__text">
          <span className="art-card__title">{artifact.title}</span>
          <span className="art-card__sub">
            {subtitle}
            {lines > 0 ? <span className="art-card__lines"> · {lines} lines</span> : null}
          </span>
        </span>
        {status(artifact, state, Boolean(onOpen))}
        <span className="art-card__go" aria-hidden="true">
          {onOpen ? (
            <Icon name="chevron-right" size={15} />
          ) : (
            <Icon name="chevron-down" size={15} />
          )}
        </span>
      </button>
      {expanded && !onOpen ? (
        <div className="art-card__source">
          <CodeBlock lang={artifact.language ?? artifact.kind} code={artifact.body} />
        </div>
      ) : null}
    </div>
  );
}
