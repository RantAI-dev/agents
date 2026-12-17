// Trustworthy saved-build identity checks for playback and geometry (re-audit N09). Playback and
// object geometry require a verified saved build and a WebAssembly build matching it exactly.

import type { MotionVersionIdentityDto, PrismVersionDto } from "@rantai/api-client";

export interface LoadedPlayerIdentity {
  engineFingerprint: string;
  fontManifestHash: string;
}

export type IdentityProblem =
  | "missing"
  | "unavailable"
  | "pending"
  | "engine_mismatch"
  | "font_mismatch"
  | "invalid_build";

export type IdentityCheck =
  | { ok: true; buildKey: string; identity: MotionVersionIdentityDto }
  | {
      ok: false;
      reason: IdentityProblem;
      identity: MotionVersionIdentityDto | null;
      savedEngine: string | null;
      loadedEngine: string | null;
      hasProof: boolean;
    };

const HEX64 = /^[0-9a-f]{64}$/;

function fail(
  reason: IdentityProblem,
  identity: MotionVersionIdentityDto | null,
  loaded: LoadedPlayerIdentity | null,
): IdentityCheck {
  return {
    ok: false,
    reason,
    identity,
    savedEngine: identity?.engineFingerprint ?? null,
    loadedEngine: loaded?.engineFingerprint ?? null,
    hasProof: Boolean(identity?.proofAvailable && identity.posterSha256),
  };
}

export function checkMotionIdentity(
  identity: MotionVersionIdentityDto | null | undefined,
  loaded: LoadedPlayerIdentity,
): IdentityCheck {
  if (!identity) return fail("missing", null, loaded);
  if (identity.state !== "ready") {
    return fail(
      identity.state === "pending" || identity.state === "rendering" ? "pending" : "unavailable",
      identity,
      loaded,
    );
  }
  const engine = identity.engineFingerprint;
  const font = identity.fontManifestHash;
  if (
    !identity.buildKey ||
    !HEX64.test(identity.buildKey) ||
    !HEX64.test(identity.sourceSha256) ||
    !identity.mediaManifestSha256 ||
    !HEX64.test(identity.mediaManifestSha256) ||
    !identity.designRevision ||
    !engine ||
    !font ||
    !HEX64.test(font)
  ) {
    return fail("invalid_build", identity, loaded);
  }
  if (engine !== loaded.engineFingerprint) return fail("engine_mismatch", identity, loaded);
  if (font !== loaded.fontManifestHash) return fail("font_mismatch", identity, loaded);
  return { ok: true, buildKey: identity.buildKey, identity };
}

export function checkSavedVersion(
  version: PrismVersionDto,
  loaded: LoadedPlayerIdentity,
): IdentityCheck {
  const identity = version.motionIdentity ?? null;
  const checked = checkMotionIdentity(identity, loaded);
  if (!checked.ok) return checked;
  if (version.contentSha256 && identity?.sourceSha256 !== version.contentSha256) {
    return fail("invalid_build", identity ?? null, loaded);
  }
  return checked;
}

export function loadedPlayerIdentity(engine: {
  status: string;
  engineFingerprint?: string;
  fontManifestHash?: string;
}): LoadedPlayerIdentity | null {
  if (engine.status !== "ready" || !engine.engineFingerprint || !engine.fontManifestHash) {
    return null;
  }
  return {
    engineFingerprint: engine.engineFingerprint,
    fontManifestHash: engine.fontManifestHash,
  };
}
