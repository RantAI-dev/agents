// Keeps hold of one chat run while the network comes and goes. The server runs a turn on its own,
// so a lost connection is never the end of an answer: the run is followed again from the last frame.
import { ApiRequestError, type ChatStreamEvent, type ChatStreamResult } from "@rantai/api-client";
import type { RantaiApi } from "../../lib/api";

/** `gone`: the run can't be followed any more; the chat itself holds whatever was kept. */
export type RunEnd = "done" | "truncated" | "cancelled" | "failed" | "gone";

export type Wait = (ms: number, signal?: AbortSignal) => Promise<void>;

/** Waits between attempts in a row; any frame starts the count again. */
const FOLLOW_DELAYS = [500, 1000, 2000, 4000, 8000, 15_000, 15_000];
/** A question that may not have arrived is worth a shorter wait before the person hears about it. */
const ASK_DELAYS = [500, 1500];

export const pause: Wait = (ms, signal) =>
  new Promise((resolve, reject) => {
    const abort = () => {
      clearTimeout(timer);
      reject(new DOMException("Aborted", "AbortError"));
    };
    if (signal?.aborted) return reject(new DOMException("Aborted", "AbortError"));
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", abort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", abort, { once: true });
  });

type Connect = (
  onEvent: (event: ChatStreamEvent) => void,
  signal?: AbortSignal,
) => Promise<ChatStreamResult>;

export interface FollowOptions {
  api: Pick<RantaiApi, "resumeChatStream">;
  chatId: string;
  runId: string;
  /** Asks the question; safe to repeat, because a run id asks once. Absent when rejoining. */
  ask?: Connect;
  onEvent: (event: ChatStreamEvent) => void;
  /** False while the connection is down, true once frames flow again. */
  onLink: (up: boolean) => void;
  /** False once the person pressed Stop: a question that may not have arrived stays unasked. */
  mayAsk?: () => boolean;
  signal?: AbortSignal | undefined;
  wait?: Wait;
}

/**
 * Follows the run to its end. Throws what the server refused the question with, the last network
 * error when the question may never have arrived, or an `AbortError`.
 */
export async function followRun({
  api,
  chatId,
  runId,
  ask,
  onEvent,
  onLink,
  mayAsk = () => true,
  signal,
  wait = pause,
}: FollowOptions): Promise<RunEnd> {
  let cursor: string | null = null;
  let tries = 0;
  let down = false;
  // Until the server has answered, the question itself is what is being retried.
  let asking = ask;
  const receive = (event: ChatStreamEvent) => {
    asking = undefined;
    tries = 0;
    if (event.id) cursor = event.id;
    if (down) onLink(true);
    down = false;
    onEvent(event);
  };
  for (;;) {
    if (tries > 0 && !mayAsk()) asking = undefined;
    const attempt = asking;
    let failure: unknown = null;
    try {
      const result = attempt
        ? await attempt(receive, signal)
        : await api.resumeChatStream(chatId, runId, cursor, receive, signal);
      if (result.outcome !== "incomplete") return result.outcome;
      asking = undefined;
    } catch (err) {
      if (signal?.aborted) throw err;
      const status = err instanceof ApiRequestError ? err.status : 0;
      // The earlier attempt did arrive, only its answer got lost.
      if (attempt && status === 409 && (tries > 0 || !mayAsk())) {
        asking = undefined;
        continue;
      }
      if (asking && status !== 0) throw err;
      if (status === 401) throw err;
      if (status >= 400 && status < 500 && status !== 408 && status !== 429) return "gone";
      failure = err;
    }
    const delay = (asking ? ASK_DELAYS : FOLLOW_DELAYS)[tries];
    if (delay === undefined) {
      if (asking) throw failure;
      return "gone";
    }
    tries += 1;
    if (!down) onLink(false);
    down = true;
    await wait(delay, signal);
  }
}

/** Asks the server to stop the run; null when it could not be reached. */
export async function cancelRun(
  api: Pick<RantaiApi, "cancelChatRun">,
  chatId: string,
  runId: string,
  wait: Wait = pause,
): Promise<string | null> {
  for (const delay of [0, 1000, 3000]) {
    if (delay > 0) await wait(delay);
    try {
      return (await api.cancelChatRun(chatId, runId)).status;
    } catch (err) {
      if (err instanceof ApiRequestError && err.status >= 400 && err.status < 500) return null;
    }
  }
  return null;
}
