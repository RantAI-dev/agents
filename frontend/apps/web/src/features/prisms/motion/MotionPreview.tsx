import { useEffect, useMemo, useRef, useState } from "react";
import { CanvasGlyph } from "../canvasGlyphs";
import "./motionPlayer.css";
import { MotionPlayer } from "./MotionPlayer";
import { renderPoster } from "./posters";
import type { MotionScene } from "./scene";
import type { MotionReview } from "./useMotionReview";
import { screenStyle } from "./useMotionStage";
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

/** Frame 0 drawn by the engine, for cards; the film glyph stands in when it can't be drawn. */
export function MotionPoster({
  scene,
  fileUrl,
}: {
  scene: MotionScene;
  fileUrl?: ((fileId: string) => string) | undefined;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [failed, setFailed] = useState(false);
  const json = useMemo(() => JSON.stringify(scene), [scene]);
  const url = useRef(fileUrl);
  url.current = fileUrl;
  useEffect(() => {
    const el = canvas.current;
    if (!el || typeof Worker === "undefined") {
      setFailed(true);
      return;
    }
    let live = true;
    const width = Math.round((el.clientWidth || 320) * (window.devicePixelRatio || 1));
    renderPoster(scene, json, width, url.current).then(
      (image) => {
        if (!live) return;
        el.width = image.width;
        el.height = image.height;
        el.getContext("2d")?.putImageData(image, 0, 0);
      },
      () => live && setFailed(true),
    );
    return () => {
      live = false;
    };
  }, [json, scene]);
  return (
    <div className="mp-poster">
      {failed ? (
        <span className="mp-poster__cover" aria-hidden="true">
          <CanvasGlyph name="film" size={22} />
        </span>
      ) : (
        <canvas ref={canvas} className="mp-poster__screen" style={screenStyle(scene)} />
      )}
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
