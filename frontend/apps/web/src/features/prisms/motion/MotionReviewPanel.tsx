import { Button, SelectMenu } from "@rantai/ui";
import { useId, useLayoutEffect } from "react";
import { downloadText } from "../canvasFiles";
import { CanvasGlyph } from "../canvasGlyphs";
import { MotionComposer } from "./MotionComposer";
import { MotionInspector } from "./MotionInspector";
import { MotionReviseBar, MotionRevisePanel } from "./MotionRevisePanel";
import { MotionThreads } from "./MotionThreads";
import "./motionReview.css";
import { rangeLabel } from "./anchor";
import { type ThreadFilter, needsReviewCount, reviewExport } from "./reviewModel";
import { PAUSED_COPY } from "./switches";
import type { MotionReview } from "./useMotionReview";

const LATEST = "latest";

/**
 * The review column of a Motion Prism: version, Comment, the composer and the threads. A guest
 * (personal invite) sees one version and can only comment: no picker, export, edit or agent.
 */
export function MotionReviewPanel({
  review,
  filter,
  title,
  guest = false,
}: {
  review: MotionReview;
  filter: ThreadFilter;
  title: string;
  guest?: boolean;
}) {
  const { draft, version, latest, revise, editor } = review;
  const { setFilter } = revise;
  const pausedId = useId();
  // Before paint: a selection the new filter hides is dropped before its count can be shown.
  useLayoutEffect(() => setFilter(filter), [setFilter, filter]);
  const behind = version !== latest;
  // A request or unsaved edits belong to one version; switching away waits until they're done.
  const locked = revise.stage !== "select" || editor.ops.length > 0;
  const unplaced = needsReviewCount(review.views);
  const fps = draft ? (review.sceneFor(draft.version)?.fps ?? 30) : 30;
  const proofReady =
    review.proof !== null && review.proof.version === version && review.editor.ops.length === 0;
  const canComment =
    review.switches.review &&
    (proofReady ||
      (review.engine === "ready" && review.geometry !== null && !review.playerUnavailable));
  const download = () =>
    downloadText(
      `${title.trim().replace(/[^\w.-]+/g, "-") || "motion"}-review.json`,
      reviewExport({
        prismId: review.prismId,
        title,
        version,
        scene: review.scene,
        views: review.views,
      }),
      "application/json",
    );

  return (
    <div className="mr-panel">
      <div className="mr-panel__bar">
        {guest ? (
          <span className="mr-panel__pinned">Version {version}</span>
        ) : (
          <SelectMenu
            ariaLabel="Film version"
            variant="inline"
            className="mr-panel__version"
            value={behind ? String(version) : LATEST}
            disabled={review.status.kind === "sending" || locked}
            options={[
              { value: LATEST, label: `Latest version (v${latest})` },
              ...[...review.versions]
                .reverse()
                .filter((v) => v !== latest)
                .map((v) => ({ value: String(v), label: `v${v}` })),
            ]}
            onChange={(value) => review.selectVersion(value === LATEST ? latest : Number(value))}
          />
        )}
        <span className="mr-grow" />
        {guest ? null : (
          <Button
            size="sm"
            variant="ghost"
            iconOnly
            aria-label="Download review JSON"
            title="Download review decisions as JSON"
            icon={<CanvasGlyph name="download" size={14} />}
            onClick={download}
            disabled={review.views.length === 0}
          />
        )}
        {editor.available && !guest ? (
          <Button
            size="sm"
            variant={editor.open ? "secondary" : "ghost"}
            iconOnly
            aria-label="Edit"
            aria-pressed={editor.open}
            title="Edit text, style and timing directly"
            icon={<CanvasGlyph name="pencil" size={14} />}
            disabled={revise.stage !== "select"}
            onClick={editor.toggleOpen}
          />
        ) : null}
        <Button
          size="sm"
          variant="primary"
          title="Comment on the current frame (C)"
          icon={<CanvasGlyph name="comment" size={13} />}
          // Without the engine no frame is confirmed on screen, so there is nothing to pin to.
          disabled={!canComment || (draft !== null && !review.dismissed)}
          aria-describedby={review.switches.review ? undefined : pausedId}
          onClick={() => review.compose()}
        >
          Comment
        </Button>
      </div>

      {behind && !guest ? (
        <p className="mr-panel__note">
          <span>Viewing v{version}. Comments post to this version.</span>
          <button type="button" className="mr-link" onClick={() => review.selectVersion(latest)}>
            Latest version
          </button>
        </p>
      ) : null}
      {unplaced > 0 ? (
        <p className="mr-panel__note">
          {unplaced === 1
            ? `1 open note needs review on v${version}.`
            : `${unplaced} open notes need review on v${version}.`}
        </p>
      ) : null}
      {review.switches.review ? (
        <GeometryNote review={review} />
      ) : (
        <output className="mr-panel__note" id={pausedId}>
          {PAUSED_COPY.review}
        </output>
      )}

      {draft && review.dismissed ? (
        <div className="mr-panel__resume">
          <span>
            Draft at{" "}
            <span className="rai-mono">
              {rangeLabel(draft.range.start, draft.range.endExclusive, fps)}
            </span>
            {draft.version !== version ? ` on v${draft.version}` : ""}
          </span>
          <span className="mr-grow" />
          <button type="button" className="mr-link" onClick={review.resume}>
            Resume
          </button>
          <button type="button" className="mr-tool" onClick={review.discard}>
            Discard
          </button>
        </div>
      ) : null}
      {draft && !review.dismissed ? <MotionComposer review={review} /> : null}

      {editor.open ? (
        <MotionInspector review={review} />
      ) : revise.stage === "select" ? (
        <>
          <MotionThreads review={review} filter={filter} />
          {revise.available ? <MotionReviseBar review={review} /> : null}
        </>
      ) : (
        <MotionRevisePanel review={review} />
      )}
    </div>
  );
}

/** Why pins are limited: the engine is still loading, failed, or refused this version. */
function GeometryNote({ review }: { review: MotionReview }) {
  const { geometry, engine } = review;
  if (review.proof && review.proof.version === review.version && review.editor.ops.length === 0) {
    return (
      <output className="mr-panel__note">
        {`Showing a confirmed still of frame ${review.proof.frame}. New comments attach to this frame only.`}
      </output>
    );
  }
  if (review.playerUnavailable) {
    return (
      <p className="mr-panel__note" role="alert">
        The player stopped, so new comments are off until a confirmed frame is shown. Threads stay
        readable.
      </p>
    );
  }
  if (geometry?.objects) return null;
  const text =
    engine === "loading"
      ? "Loading the player. Comments open once it's ready."
      : !geometry
        ? "This version can't play, so it can't take new pins."
        : engine === "failed"
          ? "The player didn't start, so new comments are off. Threads stay readable."
          : "Pins on objects are off for this version. Whole-frame comments still work.";
  return (
    <p className="mr-panel__note" role={engine === "loading" ? "status" : undefined}>
      {text}
    </p>
  );
}
