import { Button, SelectMenu } from "@rantai/ui";
import { downloadText } from "../canvasFiles";
import { CanvasGlyph } from "../canvasGlyphs";
import { MotionComposer } from "./MotionComposer";
import { MotionThreads } from "./MotionThreads";
import "./motionReview.css";
import { rangeLabel } from "./anchor";
import { type ThreadFilter, needsReviewCount, reviewExport } from "./reviewModel";
import type { MotionReview } from "./useMotionReview";

const LATEST = "latest";

/** The review column of a Motion Prism: version, Comment, the composer and the threads. */
export function MotionReviewPanel({
  review,
  filter,
  title,
}: {
  review: MotionReview;
  filter: ThreadFilter;
  title: string;
}) {
  const { draft, version, latest } = review;
  const behind = version !== latest;
  const unplaced = needsReviewCount(review.views);
  const fps = draft ? (review.sceneFor(draft.version)?.fps ?? 30) : 30;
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
        <SelectMenu
          ariaLabel="Film version"
          variant="inline"
          className="mr-panel__version"
          value={behind ? String(version) : LATEST}
          disabled={review.status.kind === "sending"}
          options={[
            { value: LATEST, label: `Latest version (v${latest})` },
            ...[...review.versions]
              .reverse()
              .filter((v) => v !== latest)
              .map((v) => ({ value: String(v), label: `v${v}` })),
          ]}
          onChange={(value) => review.selectVersion(value === LATEST ? latest : Number(value))}
        />
        <span className="mr-grow" />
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
        <Button
          size="sm"
          variant="primary"
          title="Comment on the current frame (C)"
          icon={<CanvasGlyph name="comment" size={13} />}
          disabled={!review.geometry || (draft !== null && !review.dismissed)}
          onClick={() => review.compose()}
        >
          Comment
        </Button>
      </div>

      {behind ? (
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
      <GeometryNote review={review} />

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

      <MotionThreads review={review} filter={filter} />
    </div>
  );
}

/** Why pins are limited: the engine is still loading, failed, or refused this version. */
function GeometryNote({ review }: { review: MotionReview }) {
  const { geometry, engine } = review;
  if (geometry?.objects) return null;
  const text =
    engine === "loading"
      ? "Loading the player. Comments open once it's ready."
      : !geometry
        ? "This version can't play, so it can't take new pins."
        : engine === "failed"
          ? "The player didn't load, so pins on objects are off. Whole-frame comments still work."
          : "This version can't play, so only whole-frame comments work.";
  return (
    <p className="mr-panel__note" role={engine === "loading" ? "status" : undefined}>
      {text}
    </p>
  );
}
