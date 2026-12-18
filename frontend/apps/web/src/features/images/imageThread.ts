// Where an image card sits in a chat. A proposal and the job it approved are one card: live, it is
// in the answer that proposed it; after a reload, at the stored proposal message. The job's own
// tool message only shows when its proposal is not in view.

import type { ImageProposalDto } from "@rantai/api-client";
import type { ThreadMessage } from "../workspace/chatThread";

export interface ImageCardRef {
  key: string;
  proposal: ImageProposalDto | null;
  /** The approved job to read back; `null` until one exists. */
  jobId: string | null;
}

const proposalIdOf = (m: ThreadMessage) => m.imageProposalId ?? m.imageProposal?.proposalId;

export interface ImageCardIndex {
  /** The card for a stored tool message, or `null` when another message already shows it. */
  forTool: (m: ThreadMessage) => ImageCardRef | null;
  /** The cards a streamed answer carries in its tool calls. */
  forAnswer: (m: ThreadMessage) => ImageCardRef[];
}

export function indexImageCards(messages: readonly ThreadMessage[]): ImageCardIndex {
  const jobs = new Map<string, string>();
  const storedProposals = new Set<string>();
  const liveProposals = new Set<string>();
  for (const m of messages) {
    if (m.role === "tool" && m.imageJobId) {
      const pid = proposalIdOf(m);
      if (pid) jobs.set(pid, m.imageJobId);
    } else if (m.role === "tool" && m.imageProposal && m.id === m.imageProposal.proposalId) {
      storedProposals.add(m.id);
    }
    for (const c of m.toolCalls ?? []) {
      if (c.imageProposal) liveProposals.add(c.imageProposal.proposalId);
    }
  }
  return {
    forTool(m) {
      if (m.role !== "tool") return null;
      if (m.imageJobId) {
        const pid = proposalIdOf(m);
        if (pid && (storedProposals.has(pid) || liveProposals.has(pid))) return null;
        return { key: m.imageJobId, proposal: m.imageProposal ?? null, jobId: m.imageJobId };
      }
      if (!m.imageProposal) return null;
      const pid = m.imageProposal.proposalId;
      if (liveProposals.has(pid)) return null;
      return { key: pid, proposal: m.imageProposal, jobId: jobs.get(pid) ?? null };
    },
    forAnswer(m) {
      return (m.toolCalls ?? []).flatMap((c) =>
        c.imageProposal
          ? [
              {
                key: c.imageProposal.proposalId,
                proposal: c.imageProposal,
                jobId: jobs.get(c.imageProposal.proposalId) ?? null,
              },
            ]
          : [],
      );
    },
  };
}
