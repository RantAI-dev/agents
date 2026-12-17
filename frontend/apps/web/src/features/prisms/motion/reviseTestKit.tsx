import { expect } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { MotionRevisePanel } from "./MotionRevisePanel";
import { afterSlotKey } from "./compare";
import { proposalCompareBuildKey } from "./reviseStore";
import { type ProposalScript, proposalOf, proposalRoute } from "./testProposals";
import { PRISM_ID, placedRoot, reviewHarness, versionOf } from "./testScenes";

export function revising(script: Partial<ProposalScript> = {}, opts: { version?: number } = {}) {
  const h = reviewHarness({
    versions: [versionOf(1), versionOf(2)],
    version: opts.version ?? 2,
    route: proposalRoute({ polls: [proposalOf("ready")], ...script }),
  });
  h.state.comments = [
    placedRoot("r1", "Say it warmer", { version: 2, layerId: "reveal_headline" }),
    placedRoot("r2", "Bluer can", { version: 2, layerId: "reveal_can" }),
  ];
  return h;
}

export const panel = (h: ReturnType<typeof revising>) =>
  renderToStaticMarkup(<MotionRevisePanel review={h.snap()} />);
export const sent = (h: ReturnType<typeof revising>, method: string, part: string) =>
  h.seen.filter((r) => r.method === method && r.path.includes(part));

export async function ready(script: Partial<ProposalScript> = {}) {
  const h = revising(script);
  h.snap().revise.toggle("r1");
  h.snap().revise.review();
  await h.snap().revise.submit();
  const off = h.store.attach();
  await h.tick();
  off();
  expect(h.snap().revise.stage).toBe("ready");
  return h;
}

export function afterProof(h: ReturnType<typeof revising>, patch: Record<string, unknown> = {}) {
  const p = h.snap().revise.proposal;
  const compare = h.snap().revise.compare;
  if (!p || !compare) throw new Error("proposal not ready");
  const buildKey = proposalCompareBuildKey(PRISM_ID, p.id);
  return {
    proposalId: p.id,
    candidateDigest: compare.candidateDigest,
    baseVersion: compare.baseVersion,
    nextVersion: compare.nextVersion,
    buildKey,
    slotKey: afterSlotKey(buildKey, compare.nextVersion, compare.candidateDigest),
    slotEpoch: compare.slotEpoch,
    generation: 1,
    frame: 0,
    exact: true,
    visible: true,
    ...patch,
  };
}

export function acknowledge(h: ReturnType<typeof revising>) {
  h.snap().revise.acknowledgeAfter(afterProof(h));
  expect(h.snap().revise.afterVerified).toBe(true);
}

export const acceptButton = (html: string) =>
  html.match(/<button[^>]*>Accept as v3<\/button>/)?.[0] ?? "";
