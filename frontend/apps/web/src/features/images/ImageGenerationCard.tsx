import { Button } from "@rantai/ui";
import { type ReactNode, useState } from "react";
import { ImageJobStatus } from "./ImageJobStatus";
import { ImageProposalCard } from "./ImageProposalCard";
import { IMAGE_ASKS } from "./assetActions";
import type { ImageCardRef } from "./imageThread";
import type { ImageCardApi } from "./useImageGeneration";
import "./images.css";

/** What a chat gives its image cards. */
export interface ImageGenerationHandlers {
  api: ImageCardApi;
  chatId: string;
  /** Sends a normal chat message: a new variant is a new proposal, never a direct job call. */
  ask: (text: string) => void;
}

/** The chat's handlers once it is stored; a chat without an id has no proposals to show. */
export function imageHandlers(
  api: ImageCardApi,
  thread: { chatId: string | null },
  send: (text: string, extras: { prismIds: string[] }) => void,
): ImageGenerationHandlers | undefined {
  const chatId = thread.chatId;
  return chatId ? { api, chatId, ask: (text) => send(text, { prismIds: [] }) } : undefined;
}

const SETTLED_COPY: Record<string, string> = {
  approved: "Approved. The image is on its way.",
  declined: "Skipped. Nothing was generated.",
  expired: "This proposal expired. Nothing was generated.",
};

/** One proposal and the job it approved, as one card in the chat. */
export function ImageGenerationCard({
  card,
  handlers,
  busy,
}: {
  card: ImageCardRef;
  handlers: ImageGenerationHandlers;
  /** The chat is answering, so a follow-up message can't be sent yet. */
  busy: boolean;
}) {
  const [skipped, setSkipped] = useState<"skip" | "useExisting" | null>(null);
  const ask = busy ? undefined : handlers.ask;
  const { proposal, jobId } = card;
  let body: ReactNode;
  if (jobId) {
    body = <ImageJobStatus api={handlers.api} jobId={jobId} prompt={proposal?.prompt} ask={ask} />;
  } else if (skipped) {
    body = (
      <output className="img-job__status">
        {skipped === "skip"
          ? "Skipped. Nothing was generated."
          : "Using an existing image instead."}
      </output>
    );
  } else if (proposal && proposal.status === "proposed") {
    body = (
      <ImageProposalCard
        api={handlers.api}
        chatId={handlers.chatId}
        proposal={proposal}
        ask={ask}
        onSkip={(kind) => {
          setSkipped(kind);
          handlers.ask(IMAGE_ASKS[kind]);
        }}
      />
    );
  } else {
    const ended = proposal?.status === "expired";
    body = (
      <div className="img-job">
        <output className="img-job__status">
          {SETTLED_COPY[proposal?.status ?? ""] ?? "This image proposal is no longer active."}
        </output>
        {ended ? (
          <div className="img-actions">
            <Button size="sm" disabled={!ask} onClick={() => ask?.(IMAGE_ASKS.retry)}>
              Ask again
            </Button>
          </div>
        ) : null}
      </div>
    );
  }
  return <div className="img-card">{body}</div>;
}
