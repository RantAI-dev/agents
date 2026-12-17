// Proof that a candidate's exact After frame is visibly presented. It is bound to the proposal,
// its digest, base/next version, immutable build key and the displayed slot's identity and range.

import type { MotionProposalDto } from "@rantai/api-client";
import { afterSlotKey } from "./compare";
import type { SceneCheck } from "./engine";

/** The stable comparison build key: one proposal's candidate is one immutable build. */
export const proposalCompareBuildKey = (prismId: string, proposalId: string) =>
  `${prismId}:proposal:${proposalId}`;

/** Proof that this candidate's exact After frame was actually visible on screen. */
export interface AfterAcknowledgement {
  proposalId: string;
  candidateDigest: string;
  baseVersion: number;
  nextVersion: number;
  buildKey: string;
  /** The exact candidate slot on screen; a proof without the current slot key cannot verify. */
  slotKey: string;
  /** The comparison session that produced this proof; a remount gets a distinct epoch. */
  slotEpoch: number;
  generation: number;
  frame: number;
  exact: boolean;
  visible: boolean;
}

export interface AfterProofContext {
  prismId: string;
  version: number;
  minGeneration: number;
  slotEpoch: number;
  check: ((body: string) => SceneCheck) | null;
}

/** Whether a proof names exactly this candidate's current visible exact After slot. */
export function afterProofMatches(
  proof: AfterAcknowledgement,
  p: MotionProposalDto | null,
  ctx: AfterProofContext,
): boolean {
  if (!p || !p.candidateDigest || p.state !== "ready") return false;
  if (ctx.version !== p.baseVersion || !p.candidateBody || !ctx.check) return false;
  const buildKey = proposalCompareBuildKey(ctx.prismId, p.id);
  const nextVersion = p.baseVersion + 1;
  const expectedSlot = afterSlotKey(buildKey, nextVersion, p.candidateDigest);
  if (
    proof.proposalId !== p.id ||
    proof.candidateDigest !== p.candidateDigest ||
    proof.baseVersion !== p.baseVersion ||
    proof.nextVersion !== nextVersion ||
    proof.buildKey !== buildKey ||
    proof.slotKey !== expectedSlot ||
    !Number.isSafeInteger(proof.slotEpoch) ||
    proof.slotEpoch <= 0 ||
    proof.slotEpoch !== ctx.slotEpoch ||
    proof.exact !== true ||
    proof.visible !== true ||
    !Number.isSafeInteger(proof.generation) ||
    proof.generation <= 0 ||
    proof.generation < ctx.minGeneration ||
    !Number.isSafeInteger(proof.frame) ||
    proof.frame < 0
  ) {
    return false;
  }
  const candidate = ctx.check(p.candidateBody);
  return candidate.ok && proof.frame < candidate.scene.durationFrames;
}
