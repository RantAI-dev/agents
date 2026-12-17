import type { MotionVersionIdentityDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useEffect, useMemo, useRef, useState } from "react";
import { CanvasGlyph } from "../canvasGlyphs";
import { useFocusReturn } from "../focusReturn";
import "./motionPlayer.css";
import { MotionCompare } from "./MotionCompare";
import { MotionPlayer } from "./MotionPlayer";
import { MotionProofFallback } from "./MotionProofFallback";
import { VersionIdentityNotice } from "./VersionIdentityNotice";
import { type SceneCheck, checkNow, savedScene, startEngine, useMotionEngine } from "./engine";
import type { IdentityRefreshControl } from "./identityRefresh";
import { renderPoster } from "./posters";
import type { MotionScene } from "./scene";
import { nowMs } from "./telemetry";
import type { MotionReview } from "./useMotionReview";
import { type MotionMedia, screenStyle } from "./useMotionStage";
import { type IdentityCheck, checkMotionIdentity, playbackBuildKeyFor } from "./versionIdentity";

export interface MotionPreviewProps {
  body: string;
  title: string;
  prismId?: string | undefined;
  version?: number | undefined;
  media?: MotionMedia | undefined;
  review?: MotionReview | undefined;
  /** The saved-build identity of this exact version; required for a saved version to play. */
  motionIdentity?: MotionVersionIdentityDto | null | undefined;
  /** The immutable source digest of this saved version; bound to the identity before playback. */
  contentSha256?: string | undefined;
  /** Bounded refresh state for a pending/rendering saved build. */
  identityRefresh?: IdentityRefreshControl | undefined;
  /** False while the canvas sits in a hidden tab: no comparison or proof may arm. */
  active?: boolean | undefined;
  /** Saved-build fingerprint for confirmed proof stills when the running engine differs. */
  savedEngineFingerprint?: string | null | undefined;
}

/**
 * A saved Motion Prism version. The engine judges the scene before anything plays: its validator is
 * the server's, so a film the server saved (schema 1 or 2) plays and a refused one says why.
 */
export function MotionPreview({
  body,
  title,
  prismId,
  version = 0,
  media,
  review,
  motionIdentity,
  contentSha256,
  identityRefresh,
  active = true,
  savedEngineFingerprint,
}: MotionPreviewProps) {
  const engine = useMotionEngine();
  // Opening the film starts the first-preview clock: engine, fonts and first exact frame.
  const [opening] = useState<{ at: number | null }>(() => ({ at: nowMs() }));
  const r = review && review.version === version ? review : undefined;
  const player = useRef<HTMLElement>(null);
  const comparing = Boolean(r?.revise.compare && r.revise.comparing);
  // Leaving the comparison puts focus back on the film, not on the page.
  useFocusReturn(comparing && active, () => player.current);
  // Unsaved inspector edits play here first; the engine checks them like any other body.
  const shown = r?.editor.draftBody ?? body;
  const fallbackBuildKey = `${prismId ?? "draft"}:${version}${shown === body ? "" : ":edit"}`;
  if (engine.status === "loading") return <MotionWaiting title={title} media={media} />;
  if (engine.status === "failed") {
    return (
      <MotionUnavailable
        title={title}
        body={shown}
        version={version}
        buildKey={fallbackBuildKey}
        media={media}
        review={r}
        savedEngineFingerprint={savedEngineFingerprint}
        active={active}
      />
    );
  }
  const savedVersion = prismId !== undefined && version > 0;
  let identityCheck: IdentityCheck | null = null;
  if (savedVersion) {
    const check = checkMotionIdentity(
      motionIdentity,
      {
        engineFingerprint: engine.engineFingerprint,
        fontManifestHash: engine.fontManifestHash,
      },
      { version, contentSha256: contentSha256 ?? "" },
    );
    if (!check.ok) {
      return (
        <VersionIdentityNotice
          check={check}
          identity={motionIdentity ?? null}
          media={media}
          refresh={identityRefresh}
        />
      );
    }
    identityCheck = check;
  }
  const checked = engine.check(shown);
  if (!checked.ok) return <MotionInvalid result={checked} />;
  const buildKey = playbackBuildKeyFor({
    savedVersion,
    check: identityCheck,
    prismId,
    version,
    edited: shown !== body,
  });
  if (r?.revise.compare && r.revise.comparing) {
    return (
      <MotionCompare
        compare={r.revise.compare}
        title={title}
        prismId={prismId ?? "draft"}
        version={version}
        media={media}
        onAfterVerified={r.revise.acknowledgeAfter}
        onAfterInvalidated={r.revise.invalidateAfter}
        onLeave={r.revise.leaveCompare}
        active={active}
        onCompareVisible={r.revise.setCompareVisible}
      />
    );
  }
  return (
    <MotionPlayer
      scene={checked.scene}
      title={title}
      buildKey={buildKey}
      version={version}
      media={media}
      review={review}
      opening={opening}
      sectionRef={player}
      savedEngineFingerprint={savedEngineFingerprint}
      active={active}
    />
  );
}

/** The poster while the engine loads: the server drew it, so nothing here decodes the film. */
function MotionWaiting({ title, media }: { title: string; media: MotionMedia | undefined }) {
  return (
    <output className="mp-state" aria-label={`Loading ${title}`}>
      <PosterFrame media={media} building />
      <span className="mp-state__title">Loading the player…</span>
    </output>
  );
}

/**
 * The engine didn't start. Only the server's poster of this version is shown, as a poster: no other
 * renderer stands in, and no frame is offered for comments because none is confirmed on screen.
 */
function MotionUnavailable({
  title,
  body,
  version,
  buildKey,
  media,
  savedEngineFingerprint,
  active,
  review,
}: {
  title: string;
  body: string;
  version: number;
  buildKey: string;
  media: MotionMedia | undefined;
  savedEngineFingerprint: string | null | undefined;
  active: boolean;
  review: MotionReview | undefined;
}) {
  const scene = review?.sceneFor(version) ?? savedScene(body);
  if (media?.frameProof && scene) {
    return (
      <MotionProofFallback
        key={`${version}:${buildKey}`}
        scene={scene}
        version={version}
        buildKey={buildKey}
        media={media}
        savedEngineFingerprint={savedEngineFingerprint}
        active={active}
        review={review}
        failureTitle="This film can't play in this browser"
        failureBody="The player didn't start, so it can't play or take new comments."
        onRetry={() => startEngine(true)}
      />
    );
  }
  return (
    <div className="mp-state" role="alert">
      <PosterFrame media={media} />
      <span className="mp-state__title">This film can't play in this browser</span>
      <span className="mp-state__body">
        The player didn't start, so it can't play or take new comments.
        {media?.posterUrl ? " The image is this version's saved poster." : ""}
      </span>
      <Button size="sm" onClick={() => startEngine(true)}>
        Retry
      </Button>
    </div>
  );
}

function PosterFrame({ media, building }: { media: MotionMedia | undefined; building?: boolean }) {
  const [broken, setBroken] = useState(false);
  const url = media?.posterUrl;
  if (url && !broken) {
    return <img className="mp-state__poster" src={url} alt="" onError={() => setBroken(true)} />;
  }
  return (
    <span
      className={building ? "mp-state__frame mp-state__frame--building" : "mp-state__frame"}
      aria-hidden="true"
    >
      <CanvasGlyph name="film" size={22} />
    </span>
  );
}

/** Frame 0 drawn by the engine, for cards; the film glyph stands in when it can't be drawn. */
export function MotionPoster({ body, media }: { body: string; media?: MotionMedia | undefined }) {
  const engine = useMotionEngine();
  const checked: SceneCheck | null = engine.status === "ready" ? engine.check(body) : null;
  if (!checked?.ok) {
    return (
      <div className="mp-poster">
        <span className="mp-poster__cover" aria-hidden="true">
          <CanvasGlyph name="film" size={22} />
        </span>
      </div>
    );
  }
  return <PosterCanvas scene={checked.scene} json={body} media={media} />;
}

function PosterCanvas({
  scene,
  json,
  media,
}: {
  scene: MotionScene;
  json: string;
  media: MotionMedia | undefined;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [failed, setFailed] = useState(false);
  const held = useRef(media);
  held.current = media;
  useEffect(() => {
    const el = canvas.current;
    if (!el || typeof Worker === "undefined") {
      setFailed(true);
      return;
    }
    let live = true;
    const width = Math.round((el.clientWidth || 320) * (window.devicePixelRatio || 1));
    renderPoster(scene, json, width, held.current).then(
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
  const style = useMemo(() => screenStyle(scene), [scene]);
  return (
    <div className="mp-poster">
      {failed ? (
        <span className="mp-poster__cover" aria-hidden="true">
          <CanvasGlyph name="film" size={22} />
        </span>
      ) : (
        <canvas ref={canvas} className="mp-poster__screen" style={style} />
      )}
    </div>
  );
}

/** The poster of a stored body, or null when the body is not a film the engine would play. */
export function motionPoster(body: string, media?: MotionMedia) {
  const known = checkNow(body);
  if (known ? !known.ok : savedScene(body) === null) return null;
  return <MotionPoster body={body} media={media} />;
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
  schema_unsupported: "It uses a scene format this player doesn't read.",
};

/** A scene the engine refused: what failed and where, without drawing any of it. */
export function MotionInvalid({ result }: { result: Extract<SceneCheck, { ok: false }> }) {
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
