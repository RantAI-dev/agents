// Who is watching the answer on screen, and how that watching ends: leave, stop, or sign out; and
// what the reader says about it afterwards.
import type { RantaiApi } from "@rantai/api-client";
import { type Dispatch, useMemo, useRef } from "react";
import { type Score, ScoreWriter } from "./answerScores";
import { type ChatThread, type ThreadAction, type ThreadMessage, withScores } from "./chatThread";
import { LEFT_CHAT, SIGNED_OUT } from "./chatTurn";

export function useAnswerStream(api: RantaiApi, toThread: Dispatch<ThreadAction>) {
  const { scores, dispatch } = useMemo(() => {
    const scores = new ScoreWriter(api, (scoreId, score, failed) =>
      toThread({ type: "scored", scoreId, score, failed }),
    );
    const dispatch = (action: ThreadAction) =>
      toThread(
        "thread" in action ? { ...action, thread: withScores(action.thread, scores) } : action,
      );
    return { scores, dispatch };
  }, [api, toThread]);
  const current = useRef<AbortController | null>(null);
  /** Aborted at sign-out: a question left behind in another chat must not go out after it. */
  const session = useRef(new AbortController());
  const leave = (reason = LEFT_CHAT) => {
    current.current?.abort(reason);
    current.current = null;
  };
  return {
    /** Changes the thread. A chat read while a score was being saved keeps that score. */
    dispatch,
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
