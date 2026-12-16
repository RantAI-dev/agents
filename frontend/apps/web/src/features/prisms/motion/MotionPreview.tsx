import { useMemo } from "react";
import { CanvasGlyph } from "../canvasGlyphs";
import "./motionPlayer.css";
import { MotionPlayer } from "./MotionPlayer";
import type { MotionScene } from "./scene";
import type { MotionReview } from "./useMotionReview";
import { screenStyle, useMotionStage } from "./useMotionStage";
import { type MotionParse, parseMotion } from "./validate";

export interface MotionPreviewProps {
  body: string;
  title: string;
  prismId?: string | undefined;
  version?: number | undefined;
  fileUrl?: ((fileId: string) => string) | undefined;
  review?: MotionReview | undefined;
}

/** A saved Motion Prism version: the player when the scene is valid, the reason when it is not. */
export function MotionPreview({
  body,
  title,
  prismId,
  version = 0,
  fileUrl,
  review,
}: MotionPreviewProps) {
  const parsed = useMemo(() => parseMotion(body), [body]);
  if (!parsed.ok) return <MotionInvalid result={parsed} />;
  return (
    <MotionPlayer
      scene={parsed.scene}
      title={title}
      buildKey={`${prismId ?? "draft"}:${version}`}
      version={version}
      fileUrl={fileUrl}
      review={review}
    />
  );
}

/** Frame 0 drawn by the player's own painter, for cards. */
export function MotionPoster({
  scene,
  fileUrl,
}: {
  scene: MotionScene;
  fileUrl?: ((fileId: string) => string) | undefined;
}) {
  const stage = useMotionStage(scene, { buildKey: "poster", version: 0, fileUrl });
  return (
    <div className="mp-poster">
      <canvas ref={stage.canvasRef} className="mp-poster__screen" style={screenStyle(scene)} />
    </div>
  );
}

/** The poster of a stored body, or null when the body is not a playable scene. */
export function motionPoster(body: string, fileUrl?: (fileId: string) => string) {
  const parsed = parseMotion(body);
  return parsed.ok ? <MotionPoster scene={parsed.scene} fileUrl={fileUrl} /> : null;
}

/** While a scene streams in nothing is parsed or drawn: a half-written film is not a film. */
export function MotionBuilding({ title }: { title: string }) {
  return (
    <output className="mp-state" aria-label={`Building ${title}`}>
      <span className="mp-state__frame mp-state__frame--building" aria-hidden="true">
        <CanvasGlyph name="film" size={22} />
      </span>
      <span className="mp-state__title">Building the film…</span>
      <span className="mp-state__body">It plays here once the whole scene has arrived.</span>
    </output>
  );
}

const ERROR_COPY: Record<string, string> = {
  invalid_json: "The scene isn't valid JSON.",
  scene_too_large: "The scene is larger than 512 KiB.",
};

/** A scene the validator refused: what failed and where, without drawing any of it. */
export function MotionInvalid({ result }: { result: Exclude<MotionParse, { ok: true }> }) {
  return (
    <div className="mp-state">
      <span className="mp-state__frame" aria-hidden="true">
        <CanvasGlyph name="film" size={22} />
      </span>
      <span className="mp-state__title">This version can't play</span>
      <span className="mp-state__body">
        {ERROR_COPY[result.code] ?? "Its scene doesn't match the Motion schema."}
      </span>
      <dl className="mp-state__facts">
        <div>
          <dt>Code</dt>
          <dd className="rai-mono">{result.code}</dd>
        </div>
        {result.path ? (
          <div>
            <dt>At</dt>
            <dd className="rai-mono">{result.path}</dd>
          </div>
        ) : null}
      </dl>
    </div>
  );
}
