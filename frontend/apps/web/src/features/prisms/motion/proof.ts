// Confirmed frame-still proof for a player whose engine could not run (spec §4, §7.5). The server
// returns a private PNG bound to one version, frame and engine fingerprint; nothing here infers
// geometry, and a late, mismatched or undecodable response never becomes a pannable frame.

import type { MotionFrameProof } from "@rantai/api-client";

/** The identity a displayed proof carries into the review store. */
export interface ConfirmedProof {
  version: number;
  frame: number;
  buildKey: string;
  engineFingerprint: string;
}

export interface DisplayedProof extends ConfirmedProof {
  /** Object URL of the successfully decoded image. */
  url: string;
}

const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const FINGERPRINT = /^motion-engine\/\d+$/;

/**
 * Resolves the engine fingerprint a proof must carry. A saved build's trusted fingerprint wins
 * even when the running engine differs or cannot start; otherwise the running engine is asked.
 */
export function proofFingerprint(
  saved: string | null | undefined,
  running: () => string | null,
): () => string | null {
  const known = typeof saved === "string" && FINGERPRINT.test(saved) ? saved : null;
  if (known !== null) return () => known;
  return () => {
    try {
      return running();
    } catch {
      return null;
    }
  };
}

/**
 * Verifies the proof's private headers and bytes against the exact slot on screen. A wrong
 * version, frame, engine fingerprint or non-PNG body is refused before any image is shown.
 */
export function verifyFrameProof(
  proof: MotionFrameProof,
  expected: { version: number; frame: number; engineFingerprint: string | null },
): boolean {
  if (proof.version !== expected.version || proof.frame !== expected.frame) return false;
  if (!FINGERPRINT.test(proof.engineFingerprint)) return false;
  if (
    expected.engineFingerprint !== null &&
    proof.engineFingerprint !== expected.engineFingerprint
  ) {
    return false;
  }
  if (!(proof.bytes instanceof Uint8Array) || proof.bytes.length < PNG_MAGIC.length) return false;
  return PNG_MAGIC.every((byte, i) => proof.bytes[i] === byte);
}

export interface ProofLoaderSource {
  version: number;
  buildKey: string;
  /** The page engine's fingerprint when it loaded; null when WebAssembly itself could not start. */
  fingerprint: () => string | null;
  load: (frame: number, signal?: AbortSignal) => Promise<MotionFrameProof>;
  /** Resolves only after the bytes decoded into a displayable image; returns its object URL. */
  decode: (bytes: Uint8Array) => Promise<string>;
  release?: (url: string) => void;
  onConfirmed: (proof: DisplayedProof | null) => void;
}

/** The slot a proof image is actually displayed in; a stale or edited slot cannot bind. */
export interface ProofSlot {
  epoch: number;
  version: number;
  frame: number;
  buildKey: string;
  unsavedEdits: boolean;
}

/**
 * Binds a proof only from the currently displayed image element: same epoch, version, frame,
 * build and no unsaved inspector edits. Returns false (and binds nothing) for stale events.
 */
export function confirmDisplayedProof(
  shown: DisplayedProof,
  slot: ProofSlot,
  current: ProofSlot,
  bind: (proof: ConfirmedProof | null) => void,
): boolean {
  if (
    slot.unsavedEdits ||
    current.unsavedEdits ||
    slot.epoch !== current.epoch ||
    slot.version !== current.version ||
    slot.frame !== current.frame ||
    slot.buildKey !== current.buildKey ||
    shown.version !== current.version ||
    shown.frame !== current.frame ||
    shown.buildKey !== current.buildKey
  ) {
    return false;
  }
  bind({
    version: shown.version,
    frame: shown.frame,
    buildKey: shown.buildKey,
    engineFingerprint: shown.engineFingerprint,
  });
  return true;
}

export interface ProofLoader {
  /** Starts a fresh request; any earlier request, decode or displayed proof is invalidated. */
  request: (frame: number) => Promise<DisplayedProof | null>;
  clear: () => void;
  dispose: () => void;
  displayed: () => DisplayedProof | null;
}

export function createProofLoader(source: ProofLoaderSource): ProofLoader {
  let token = 0;
  let active: AbortController | null = null;
  let current: DisplayedProof | null = null;

  const clear = () => {
    token += 1;
    active?.abort();
    active = null;
    if (current) {
      const url = current.url;
      current = null;
      source.release?.(url);
    }
    source.onConfirmed(null);
  };

  const request = async (frame: number): Promise<DisplayedProof | null> => {
    clear();
    if (!Number.isSafeInteger(frame) || frame < 0) return null;
    const mine = token;
    const controller = new AbortController();
    active = controller;
    let proof: MotionFrameProof;
    try {
      proof = await source.load(frame, controller.signal);
    } catch {
      return null;
    }
    if (mine !== token) return null;
    if (
      !verifyFrameProof(proof, {
        version: source.version,
        frame,
        engineFingerprint: source.fingerprint(),
      })
    ) {
      return null;
    }
    let url: string;
    try {
      url = await source.decode(proof.bytes);
    } catch {
      return null;
    }
    if (mine !== token) {
      source.release?.(url);
      return null;
    }
    const shown: DisplayedProof = {
      version: proof.version,
      frame: proof.frame,
      buildKey: source.buildKey,
      engineFingerprint: proof.engineFingerprint,
      url,
    };
    current = shown;
    source.onConfirmed(shown);
    return shown;
  };

  return {
    request,
    clear,
    dispose: clear,
    displayed: () => current,
  };
}
