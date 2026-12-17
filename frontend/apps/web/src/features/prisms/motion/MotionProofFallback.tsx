// Server-confirmed frame stills when the player cannot run (spec §4, §7.5). Only a decoded image
// whose version, frame and engine fingerprint match the current slot enables a one-frame note; a
// poster alone stays read-only and never offers coordinates or a guessed frame.

import type { MotionFrameProof } from "@rantai/api-client";
import { engineFingerprint } from "@rantai/motion-engine";
import { Button } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import { CanvasGlyph } from "../canvasGlyphs";
import { clampFrame } from "./playback";
import {
  type DisplayedProof,
  type ProofSlot,
  confirmDisplayedProof,
  createProofLoader,
  proofFingerprint,
} from "./proof";
import type { MotionScene } from "./scene";
import type { MotionReview } from "./useMotionReview";
import type { MotionMedia } from "./useMotionStage";

export interface MotionProofFallbackProps {
  scene: MotionScene | null;
  version: number;
  buildKey: string;
  media?: MotionMedia | undefined;
  /** Saved-build engine fingerprint; a proof of that build verifies even if this engine differs. */
  savedEngineFingerprint?: string | null | undefined;
  /** False while the preview sits in a hidden tab: no proof request or binding may arm. */
  active?: boolean | undefined;
  review?: MotionReview | undefined;
  initialFrame?: number;
  failureTitle: string;
  failureBody: string;
  onRetry?: (() => void) | undefined;
}

type ProofState =
  | { status: "loading"; shown: null }
  | { status: "ready"; shown: DisplayedProof; epoch: number }
  | { status: "unavailable"; shown: null };

function decodeProofImage(bytes: Uint8Array): Promise<string> {
  if (
    typeof URL === "undefined" ||
    typeof Image === "undefined" ||
    typeof URL.createObjectURL !== "function"
  ) {
    return Promise.reject(new Error("decode_unavailable"));
  }
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(new Blob([bytes], { type: "image/png" }));
    const image = new Image();
    let settled = false;
    const fail = () => {
      if (settled) return;
      settled = true;
      URL.revokeObjectURL(url);
      reject(new Error("decode_failed"));
    };
    const pass = () => {
      if (settled) return;
      settled = true;
      resolve(url);
    };
    image.onerror = fail;
    image.onload = () => {
      try {
        if (typeof image.decode === "function") void image.decode().then(pass, fail);
        else pass();
      } catch {
        fail();
      }
    };
    image.src = url;
    if (image.complete && image.naturalWidth > 0) pass();
  });
}

function runningFingerprint(): string | null {
  try {
    return engineFingerprint();
  } catch {
    // WebAssembly could not start in this browser; the canonical proof header is still verified.
    return null;
  }
}

export function MotionProofFallback({
  scene,
  version,
  buildKey,
  media,
  savedEngineFingerprint,
  active = true,
  review,
  initialFrame = 0,
  failureTitle,
  failureBody,
  onRetry,
}: MotionProofFallbackProps) {
  const total = scene?.durationFrames ?? 0;
  const last = Math.max(0, total - 1);
  const [frame, setFrame] = useState(() => clampFrame(initialFrame, total || 1));
  const [state, setState] = useState<ProofState>({ status: "loading", shown: null });
  const mediaRef = useRef(media);
  mediaRef.current = media;
  const sceneRef = useRef(scene);
  sceneRef.current = scene;
  const bindProofRef = useRef(review?.bindProof);
  bindProofRef.current = review?.bindProof;
  const unsavedEdits = (review?.editor.ops.length ?? 0) > 0;
  const hasProof =
    active && typeof media?.frameProof === "function" && scene !== null && !unsavedEdits;
  const durationFrames = scene?.durationFrames ?? 0;
  const epoch = useRef(0);
  const slot = useRef<ProofSlot>({
    epoch: 0,
    version,
    frame,
    buildKey,
    unsavedEdits,
  });
  slot.current = { epoch: epoch.current, version, frame, buildKey, unsavedEdits };
  const invalidate = () => {
    epoch.current += 1;
    bindProofRef.current?.(null);
  };

  // A different cut always starts at its own frame 0; the old proof is cleared by the effect.
  useEffect(() => {
    setFrame((current) => clampFrame(current, total || 1));
  }, [total]);
  useEffect(() => {
    epoch.current += 1;
    const mine = epoch.current;
    let disposed = false;
    const now = mediaRef.current;
    const activeScene = sceneRef.current;
    if (
      !hasProof ||
      !now?.frameProof ||
      !activeScene ||
      activeScene.durationFrames !== durationFrames ||
      frame < 0 ||
      frame >= durationFrames
    ) {
      setState({ status: "unavailable", shown: null });
      bindProofRef.current?.(null);
      return;
    }
    setState({ status: "loading", shown: null });
    bindProofRef.current?.(null);
    const expected = proofFingerprint(savedEngineFingerprint, runningFingerprint);
    const loader = createProofLoader({
      version,
      buildKey,
      fingerprint: expected,
      load: (wanted: number, signal?: AbortSignal): Promise<MotionFrameProof> => {
        const fn = mediaRef.current?.frameProof;
        return fn ? fn(wanted, signal) : Promise.reject(new Error("proof_unavailable"));
      },
      decode: decodeProofImage,
      release: (url) => {
        try {
          URL.revokeObjectURL(url);
        } catch {
          // The object URL was already released.
        }
      },
      onConfirmed: () => undefined,
    });
    void loader.request(frame).then((shown) => {
      if (disposed || mine !== epoch.current) return;
      if (!shown) {
        setState({ status: "unavailable", shown: null });
        bindProofRef.current?.(null);
        return;
      }
      // Decoded bytes are not yet a displayed picture: binding waits for the img onLoad below.
      setState({ status: "ready", shown, epoch: mine });
    });
    return () => {
      disposed = true;
      loader.dispose();
      bindProofRef.current?.(null);
    };
  }, [version, buildKey, frame, durationFrames, hasProof, savedEngineFingerprint]);

  const ready = state.status === "ready" ? state.shown : null;
  const readyEpoch = state.status === "ready" ? state.epoch : 0;
  const poster = media?.posterUrl;
  const reportError = (shown: DisplayedProof, mine: number) => {
    if (mine !== epoch.current) return;
    try {
      URL.revokeObjectURL(shown.url);
    } catch {
      // Best-effort release.
    }
    invalidate();
    setState({ status: "unavailable", shown: null });
  };
  const reportLoad = (shown: DisplayedProof, mine: number) => {
    if (mine !== epoch.current) return;
    confirmDisplayedProof(shown, { ...slot.current, epoch: mine }, slot.current, (proof) =>
      bindProofRef.current?.(proof),
    );
  };
  const retry = () => {
    invalidate();
    setState({ status: "loading", shown: null });
    onRetry?.();
  };
  const body =
    ready !== null
      ? `Showing the confirmed v${version} frame ${frame}. New comments attach to this exact frame only.`
      : state.status === "loading"
        ? `Loading the confirmed v${version} frame…`
        : failureBody;

  return (
    <div className="mp-state mp-proof" role={ready ? "status" : "alert"}>
      {ready ? (
        <img
          key={`${readyEpoch}:${ready.url}`}
          className="mp-state__poster mp-proof__still"
          src={ready.url}
          alt={`Confirmed frame ${frame} of v${version}`}
          onLoad={() => reportLoad(ready, readyEpoch)}
          onError={() => reportError(ready, readyEpoch)}
        />
      ) : poster ? (
        <img className="mp-state__poster" src={poster} alt="" />
      ) : (
        <span className="mp-state__frame" aria-hidden="true">
          <CanvasGlyph name="film" size={22} />
        </span>
      )}
      <span className="mp-state__title">{failureTitle}</span>
      <span className="mp-state__body">{body}</span>
      {hasProof && scene ? (
        <>
          <div className="mp-proof__controls">
            <Button
              size="sm"
              variant="ghost"
              disabled={frame === 0}
              onClick={() => setFrame(clampFrame(frame - 1, total))}
            >
              Previous confirmed frame
            </Button>
            <input
              type="range"
              className="mp-scrub"
              min={0}
              max={last}
              step={1}
              value={frame}
              aria-label="Confirmed frame"
              aria-valuetext={`Frame ${frame} of ${last}`}
              onChange={(e) => setFrame(clampFrame(Number(e.target.value), total))}
            />
            <Button
              size="sm"
              variant="ghost"
              disabled={frame >= last}
              onClick={() => setFrame(clampFrame(frame + 1, total))}
            >
              Next confirmed frame
            </Button>
            <span className="mp-proof__frame rai-mono">
              Frame {frame} of {last}
            </span>
          </div>
          {state.status === "unavailable" ? (
            <span className="mp-state__body">
              No confirmed still is available for this frame. Only the saved poster is shown.
            </span>
          ) : null}
        </>
      ) : null}
      {onRetry ? (
        <Button size="sm" onClick={retry}>
          Retry
        </Button>
      ) : null}
    </div>
  );
}
