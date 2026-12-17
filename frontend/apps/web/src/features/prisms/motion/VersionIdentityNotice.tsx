// A saved version whose build is unavailable or does not match this player: show the saved proof
// and an update path, with no canvas and no object coordinates.

import type { MotionVersionIdentityDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { CanvasGlyph } from "../canvasGlyphs";
import type { IdentityRefreshControl } from "./identityRefresh";
import type { MotionMedia } from "./useMotionStage";
import type { IdentityCheck } from "./versionIdentity";

type FailedCheck = Extract<IdentityCheck, { ok: false }>;

const COPY: Record<FailedCheck["reason"], { title: string; body: string; update: boolean }> = {
  pending: {
    title: "This version's proof is still being prepared",
    body: "Playback and object comments start when the saved build's proof is ready.",
    update: false,
  },
  loading: {
    title: "Loading the player",
    body: "Playback and object comments start when this browser's player build is ready.",
    update: false,
  },
  engine_mismatch: {
    title: "This version was saved with a different player build",
    body: "Update the player to play this saved cut. Object comments stay off until the builds match.",
    update: true,
  },
  font_mismatch: {
    title: "This version uses different saved fonts",
    body: "Update the player to play this saved cut with its saved fonts.",
    update: true,
  },
  unavailable: {
    title: "This version's saved build is unavailable",
    body: "Its saved proof can still be read, but playback and object comments stay off.",
    update: false,
  },
  missing: {
    title: "This version has no verified saved build",
    body: "Playback and object comments need a verified saved build for this version.",
    update: false,
  },
  invalid_build: {
    title: "This version's saved build could not be verified",
    body: "Its saved proof can still be read, but playback and object comments stay off.",
    update: false,
  },
};

export function VersionIdentityNotice({
  check,
  identity,
  media,
  refresh,
}: {
  check: FailedCheck;
  identity: MotionVersionIdentityDto | null;
  media?: MotionMedia | undefined;
  refresh?: IdentityRefreshControl | undefined;
}) {
  const copy = COPY[check.reason];
  const proofUrl = check.hasProof ? media?.posterUrl : null;
  const pending = check.reason === "pending";
  const refreshing = refresh?.state.status === "refreshing";
  const exhausted = refresh?.state.status === "exhausted";
  return (
    <div className="mp-state" role="alert">
      {proofUrl ? (
        <img className="mp-state__poster" src={proofUrl} alt="" />
      ) : (
        <span className="mp-state__frame" aria-hidden="true">
          <CanvasGlyph name="film" size={22} />
        </span>
      )}
      <span className="mp-state__title">{copy.title}</span>
      <span className="mp-state__body">
        {copy.body}
        {proofUrl ? " The image is this version's last saved proof." : ""}
      </span>
      {pending && refresh ? (
        <span className="mp-state__body" aria-live="polite">
          {refreshing
            ? "Checking the saved build now…"
            : exhausted
              ? "The proof still isn't ready. Check again."
              : "Checking again automatically while the build is prepared."}
        </span>
      ) : null}
      {check.savedEngine && check.loadedEngine && copy.update ? (
        <span className="mp-state__body">
          This player's build doesn't match this saved cut. Update to view it.
        </span>
      ) : null}
      {copy.update ? (
        <Button size="sm" onClick={() => window.location.reload()}>
          Update player
        </Button>
      ) : null}
      {pending && refresh ? (
        <Button size="sm" variant="ghost" disabled={refreshing} onClick={refresh.onRetry}>
          Check again
        </Button>
      ) : null}
    </div>
  );
}
