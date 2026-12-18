import type { MotionProposalDto } from "@rantai/api-client";
import { Button } from "@rantai/ui";
import { useCallback, useContext, useEffect, useState } from "react";
import { ENDED_COPY, PROGRESS_COPY, endedOutcomes, isWorking } from "../prisms/motion/reviseModel";
import { POLL_DEFAULT, POLL_MAX, POLL_MIN, problemOf } from "../prisms/motion/reviseSupport";
import { PrismChatContext } from "../prisms/prismChat";

interface Props {
  id: string;
  prismId: string;
  content: string;
}

/** One durable tool entry. Opening a chat only reads the job and never asks the model again. */
export function MotionPreviewMessage({ id, prismId, content }: Props) {
  const chat = useContext(PrismChatContext);
  const api = chat?.api;
  const [proposal, setProposal] = useState<MotionProposalDto | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [cancelling, setCancelling] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const refresh = useCallback(() => setAttempt((n) => n + 1), []);
  useEffect(() => {
    if (!api || cancelling) return;
    if (attempt > 0) setError(null);
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let misses = 0;
    const read = async () => {
      try {
        const next = await api.getMotionProposal(prismId, id);
        if (!live) return;
        setProposal(next);
        setError(null);
        misses = 0;
        if (isWorking(next.state)) {
          timer = setTimeout(
            read,
            Math.max(POLL_MIN, Math.min(POLL_MAX, next.retryAfterMs ?? POLL_DEFAULT)),
          );
        } else if (next.state === "ready") {
          const remaining = Date.parse(next.expiresAt) - Date.now();
          if (remaining > 0) timer = setTimeout(read, remaining + 500);
        }
      } catch (err) {
        if (!live) return;
        if (problemOf(err).kind === "offline" && ++misses < 4) {
          timer = setTimeout(read, POLL_DEFAULT * misses);
          return;
        }
        setError(
          problemOf(err).kind === "denied"
            ? "This preview is no longer available."
            : "Couldn’t load this preview.",
        );
      }
    };
    void read();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [api, prismId, id, cancelling, attempt]);

  const cancel = async () => {
    if (!api || cancelling) return;
    setCancelling(true);
    try {
      await api.discardMotionProposal(prismId, id);
    } catch {
      setError("Couldn’t cancel. Check the preview again.");
    } finally {
      setCancelling(false);
    }
  };
  const state = proposal?.state;
  const ended = state ? ENDED_COPY[state] : undefined;
  const status =
    error ??
    (state === "ready"
      ? "Preview ready. Review the changes before saving."
      : state === "accepted"
        ? `Saved as v${proposal?.acceptedVersion}.`
        : ended
          ? `${ended.title}. ${ended.body}`
          : PROGRESS_COPY[state ?? "queued"]);
  return (
    <>
      <li className="msg msg--user">
        <div className="msg__body">{content}</div>
      </li>
      <li className="msg msg--assistant">
        <div className="msg__body motion-chat">
          <output>{status}</output>
          {error ? (
            <Button variant="ghost" size="sm" onClick={refresh}>
              Check again
            </Button>
          ) : proposal && chat ? (
            isWorking(proposal.state) ? (
              <Button variant="ghost" size="sm" disabled={cancelling} onClick={cancel}>
                Cancel preview
              </Button>
            ) : proposal.state === "ready" ? (
              <Button
                size="sm"
                variant="primary"
                onClick={() => chat.compare({ prismId, proposal, refresh })}
              >
                Review changes
              </Button>
            ) : (
              <>
                {endedOutcomes(proposal).map((outcome) => (
                  <span key={outcome.rootId}>{outcome.summary}</span>
                ))}
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => chat.open(prismId, proposal.acceptedVersion ?? null)}
                >
                  Open film
                </Button>
              </>
            )
          ) : null}
        </div>
      </li>
    </>
  );
}
