import { Icon, cx } from "@rantai/ui";
import { useState } from "react";
import { CanvasGlyph, KIND_GLYPHS } from "../prisms/canvasGlyphs";
import "./artifactCard.css";
import { CodeBlock } from "./MarkdownBody";
import type { ArtifactCheck, UnsavedReason } from "./artifactSync";
import { type ParsedArtifact, artifactSubtitle } from "./artifacts";

export interface ArtifactCardState {
  /** The exact Prism version this card saved; null until saved. */
  version: number | null;
  saving: boolean;
  failed: boolean;
  /** The Prism got newer versions elsewhere, which this answer does not have. */
  conflict?: boolean;
  /** The head that conflict lost to, which a deliberate replace names. */
  newerVersion?: number | undefined;
  /** Why the server kept this artifact out of the Prism. */
  unsaved?: UnsavedReason | undefined;
  /** How the server's check of that version stands, when there is something to say. */
  check?: ArtifactCheck | undefined;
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
  /** Saves this answer on top of the newer versions. */
  onReplaceNewer?: (() => void) | undefined;
  /** Saves the artifact of a cut-off answer as it stands. */
  onKeepIncomplete?: (() => void) | undefined;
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
  if (artifact.incomplete) {
    return <span className="art-card__meta art-card__meta--warn">Cut off</span>;
  }
  if (state.saving) return <span className="art-card__meta">Saving…</span>;
  if (state.failed)
    return <span className="art-card__meta art-card__meta--warn">Not saved · Retry</span>;
  if (state.conflict) return <span className="art-card__meta art-card__meta--warn">Not saved</span>;
  if (state.unsaved === "draft") return <span className="art-card__meta">Draft</span>;
  if (state.unsaved === "cut-off" || state.unsaved === "placeholder")
    return <span className="art-card__meta art-card__meta--warn">Not saved</span>;
  if (state.check === "checking") return <span className="art-card__meta">Checking…</span>;
  if (state.check === "fixing") return <span className="art-card__meta">Fixing an error…</span>;
  if (state.check === "broken")
    return <span className="art-card__meta art-card__meta--warn">Has errors</span>;
  if (state.check === "unchecked")
    return (
      <span
        className="art-card__meta"
        title="The checker couldn't run, so nothing is published yet"
      >
        v{state.version} · Not checked
      </span>
    );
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
export function ArtifactCard({
  artifact,
  state = IDLE_CARD,
  onOpen,
  onReplaceNewer,
  onKeepIncomplete,
}: ArtifactCardProps) {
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
      {state.conflict && !state.saving && onReplaceNewer ? (
        <p className="art-card__conflict">
          {state.newerVersion !== undefined
            ? `v${state.newerVersion} was saved after this answer started.`
            : "This Prism was edited after this answer's version."}
          <button type="button" className="art-card__choice" onClick={onReplaceNewer}>
            {state.newerVersion !== undefined
              ? `Replace v${state.newerVersion}`
              : "Save this one on top"}
          </button>
        </p>
      ) : null}
      {state.unsaved === "draft" ? (
        <p className="art-card__conflict">Written before a tool step, so it was not saved.</p>
      ) : null}
      {state.unsaved === "placeholder" ? (
        <p className="art-card__conflict">
          It still holds a placeholder for hidden personal data, so it can't be saved.
        </p>
      ) : null}
      {state.unsaved === "cut-off" && !artifact.incomplete && !state.saving ? (
        <p className="art-card__conflict">
          The answer hit its length limit, so this may be unfinished.
          {onKeepIncomplete ? (
            <button type="button" className="art-card__choice" onClick={onKeepIncomplete}>
              Save anyway
            </button>
          ) : null}
        </p>
      ) : null}
      {artifact.incomplete ? (
        <p className="art-card__conflict">The answer stopped here. Retry to get the whole one.</p>
      ) : null}
      {expanded && !onOpen ? (
        <div className="art-card__source">
          <CodeBlock lang={artifact.language ?? artifact.kind} code={artifact.body} />
        </div>
      ) : null}
    </div>
  );
}
