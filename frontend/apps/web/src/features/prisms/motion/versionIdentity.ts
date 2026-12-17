// Trustworthy saved-build identity checks for playback and geometry (re-audit N09). Playback and
// object geometry require a verified saved build and a WebAssembly build matching it exactly, bound
// to the actual version number and source digest.

import type { MotionVersionIdentityDto, PrismVersionDto } from "@rantai/api-client";

export interface LoadedPlayerIdentity {
  engineFingerprint: string;
  fontManifestHash: string;
}

export interface ExpectedVersionIdentity {
  version?: number | undefined;
  contentSha256?: string | undefined;
}

export type IdentityProblem =
  | "missing"
  | "unavailable"
  | "pending"
  | "loading"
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
const ENGINE = /^motion-engine\/[A-Za-z0-9._-]+$/;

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

/** The saved engine fingerprint only when the identity is for this exact version and source. */
export function savedEngineFingerprintFor(version: PrismVersionDto): string | null {
  const identity = version.motionIdentity;
  if (!identity) return null;
  if (identity.version !== version.version) return null;
  if (!HEX64.test(version.contentSha256) || identity.sourceSha256 !== version.contentSha256) {
    return null;
  }
  const engine = identity.engineFingerprint?.trim() ?? "";
  return ENGINE.test(engine) ? engine : null;
}

export function checkMotionIdentity(
  identity: MotionVersionIdentityDto | null | undefined,
  loaded: LoadedPlayerIdentity | null,
  expected?: ExpectedVersionIdentity,
): IdentityCheck {
  if (!identity) return fail("missing", null, loaded);
  if (!Number.isSafeInteger(identity.version) || identity.version < 1) {
    return fail("invalid_build", identity, loaded);
  }
  if (expected?.version !== undefined && identity.version !== expected.version) {
    return fail("invalid_build", identity, loaded);
  }
  if (!identity.sourceSha256 || !HEX64.test(identity.sourceSha256)) {
    return fail("invalid_build", identity, loaded);
  }
  if (expected?.contentSha256 !== undefined) {
    if (!HEX64.test(expected.contentSha256) || identity.sourceSha256 !== expected.contentSha256) {
      return fail("invalid_build", identity, loaded);
    }
  }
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
    !ENGINE.test(engine) ||
    !font ||
    !HEX64.test(font)
  ) {
    return fail("invalid_build", identity, loaded);
  }
  if (!loaded) return fail("loading", identity, null);
  if (engine !== loaded.engineFingerprint) return fail("engine_mismatch", identity, loaded);
  if (font !== loaded.fontManifestHash) return fail("font_mismatch", identity, loaded);
  return { ok: true, buildKey: identity.buildKey, identity };
}

export function checkSavedVersion(
  version: PrismVersionDto,
  loaded: LoadedPlayerIdentity | null,
): IdentityCheck {
  return checkMotionIdentity(version.motionIdentity ?? null, loaded, {
    version: version.version,
    contentSha256: version.contentSha256,
  });
}

/** Playback invalidation key: a verified saved version uses its saved build key, not its number. */
export function playbackBuildKeyFor(input: {
  savedVersion: boolean;
  check: IdentityCheck | null;
  prismId?: string | undefined;
  version: number;
  edited: boolean;
}): string {
  const base =
    input.savedVersion && input.check?.ok
      ? input.check.buildKey
      : `${input.prismId ?? "draft"}:${input.version}`;
  return input.edited ? `${base}:edit` : base;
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
