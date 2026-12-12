import { ApiRequestError, type ChatDetailDto } from "@rantai/api-client";
import { Button, EmptyState } from "@rantai/ui";
import { useEffect, useRef, useState } from "react";
import type { RantaiApi } from "../../lib/api";
import { type Resource, failureCopy, failureOf } from "../../lib/resource";
import "./chatUx.css";

/** The saved chat the URL names that is not on screen yet, or `null` when they agree. */
export function pendingChatId(opts: {
  onChatView: boolean;
  routeChatId: string | null;
  threadChatId: string | null;
}): string | null {
  const { onChatView, routeChatId, threadChatId } = opts;
  return onChatView && routeChatId && routeChatId !== threadChatId ? routeChatId : null;
}

type Failure = Extract<Resource<never>, { kind: "error" }> & { chatId: string; missing: boolean };

/**
 * Loads the chat the URL asks for. The URL is the only trigger, so opening chats quickly or
 * pressing Back can never show one chat under another one's address.
 */
export function useRouteChat(
  api: RantaiApi,
  pendingId: string | null,
  onLoaded: (detail: ChatDetailDto, askedAt: number) => void,
) {
  const [failure, setFailure] = useState<Failure | null>(null);
  const [attempt, setAttempt] = useState(0);
  const loadedRef = useRef(onLoaded);
  loadedRef.current = onLoaded;

  // biome-ignore lint/correctness/useExhaustiveDependencies: `attempt` re-runs the load on Try again.
  useEffect(() => {
    if (!pendingId) return;
    let active = true;
    const askedAt = Date.now();
    setFailure(null);
    void api.getChat(pendingId).then(
      (detail) => {
        if (active) loadedRef.current(detail, askedAt);
      },
      (err: unknown) => {
        const missing = err instanceof ApiRequestError && err.status === 404;
        if (active) setFailure({ kind: "error", chatId: pendingId, missing, ...failureOf(err) });
      },
    );
    return () => {
      active = false;
    };
  }, [api, pendingId, attempt]);

  return {
    failure: failure && failure.chatId === pendingId ? failure : null,
    retry: () => setAttempt((n) => n + 1),
  };
}

/** Stands in for the thread and composer until the chat is here, so nothing can be sent early. */
export function ChatOpening({
  failure,
  onRetry,
  onNewChat,
}: {
  failure: Pick<Failure, "reason" | "missing"> | null;
  onRetry: () => void;
  onNewChat: () => void;
}) {
  if (failure) {
    return (
      <div className="chat-open chat-open--failed">
        <EmptyState
          icon="alert"
          title={failure.missing ? "This chat is gone" : "This chat didn't open"}
          description={
            failure.missing
              ? "It was deleted, or it belongs to another account."
              : failureCopy(failure.reason)
          }
          action={
            failure.missing ? (
              <Button onClick={onNewChat}>New chat</Button>
            ) : (
              <Button onClick={onRetry}>Try again</Button>
            )
          }
        />
      </div>
    );
  }
  return (
    <output className="chat-open" aria-label="Opening chat">
      <span className="chat-open__line chat-open__line--ask" />
      <span className="chat-open__line" />
      <span className="chat-open__line" />
      <span className="chat-open__line chat-open__line--short" />
    </output>
  );
}
