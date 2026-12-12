// Who is watching the answer on screen, and how that watching ends: leave, stop, or sign out.
import { useRef } from "react";
import { LEFT_CHAT, SIGNED_OUT } from "./chatTurn";

export function useAnswerStream() {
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
    session: (): AbortSignal => session.current.signal,
  };
}
