// Who is watching the answer on screen, and how that watching ends: leave, stop, or sign out; and
// what the reader says about it afterwards.
import type { RantaiApi } from "@rantai/api-client";
import { type Dispatch, useMemo, useRef } from "react";
import { type Score, ScoreWriter } from "./answerScores";
import type { ChatThread, ThreadAction, ThreadMessage } from "./chatThread";
import { LEFT_CHAT, SIGNED_OUT } from "./chatTurn";

export function useAnswerStream(api: RantaiApi, dispatch: Dispatch<ThreadAction>) {
  const scores = useMemo(
    () =>
      new ScoreWriter(api, (scoreId, score, failed) =>
        dispatch({ type: "scored", scoreId, score, failed }),
      ),
    [api, dispatch],
  );
  const current = useRef<AbortController | null>(null);
  /** Aborted at sign-out: a question left behind in another chat must not go out after it. */
  const session = useRef(new AbortController());
  const leave = (reason = LEFT_CHAT) => {
    current.current?.abort(reason);
    current.current = null;
  };
  return {
    /** Starts watching a new turn; its signal carries everything below. */
    watch: (): AbortSignal => {
      const controller = new AbortController();
      current.current = controller;
      return controller.signal;
    },
    /** Stops watching; unlike Stop, the answer goes on and is there on the way back. */
    leave: () => leave(),
    /** Ends the answer on the server too and keeps what was written so far. */
    stop: () => current.current?.abort(),
    signOut: () => {
      session.current.abort(SIGNED_OUT);
      leave(SIGNED_OUT);
    },
    /** What an answer's buttons call; `undefined` while the answer cannot be scored. */
    scorerIn: (thread: ChatThread) => (message: ThreadMessage) => {
      const { chatId } = thread;
      const { scoreId, score = null } = message;
      if (!chatId || !scoreId) return undefined;
      return (next: Score) => scores.set(chatId, scoreId, score, next);
    },
    session: (): AbortSignal => session.current.signal,
  };
}
