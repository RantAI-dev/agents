// A reader's score for an answer: shown at once, saved one write at a time.
import type { AnswerScoreDto, RantaiApi, ScoreReason } from "@rantai/api-client";

export type Score = AnswerScoreDto | null;

export const SCORE_REASONS: readonly { id: ScoreReason; label: string }[] = [
  { id: "inaccurate", label: "Inaccurate" },
  { id: "wrong_language", label: "Wrong language" },
  { id: "too_long", label: "Too long" },
  { id: "other", label: "Other" },
];

export function reasonLabel(reason: ScoreReason | null | undefined): string {
  return SCORE_REASONS.find((r) => r.id === reason)?.label ?? "No reason given";
}

type ScoreApi = Pick<RantaiApi, "scoreAnswer" | "removeAnswerScore">;

const same = (a: Score, b: Score) =>
  a?.helpful === b?.helpful && (a?.reason ?? null) === (b?.reason ?? null);

/** A chat read this long after a save may still have been answered before it. */
const LATE_READ_MS = 15_000;

interface Job {
  saved: Score;
  wanted: Score;
  /** When the last write ended; unset while one is on its way. */
  endedAt?: number;
}

/**
 * Saves scores. While one is on its way the latest choice for that answer waits: two that overtake
 * each other would leave the server on the older one.
 */
export class ScoreWriter {
  #jobs = new Map<string, Job>();

  constructor(
    private readonly api: ScoreApi,
    private readonly show: (messageId: string, score: Score, failed: boolean) => void,
    private readonly now: () => number = Date.now,
  ) {}

  /** `shown` is what the answer carried before this choice. */
  set(chatId: string, messageId: string, shown: Score, score: Score): void {
    this.show(messageId, score, false);
    const job = this.#jobs.get(messageId);
    if (job && job.endedAt === undefined) {
      job.wanted = score;
      return;
    }
    void this.#save(chatId, messageId, { saved: shown, wanted: score });
  }

  /** The choice a chat that was just read may not know about yet; `undefined` when there is none. */
  newer(messageId: string): Score | undefined {
    const job = this.#jobs.get(messageId);
    if (!job) return undefined;
    if (job.endedAt !== undefined && this.now() - job.endedAt > LATE_READ_MS) {
      this.#jobs.delete(messageId);
      return undefined;
    }
    return job.wanted;
  }

  async #save(chatId: string, messageId: string, job: Job) {
    this.#jobs.set(messageId, job);
    // A write that failed may still have arrived, so the choice after it is always sent.
    let unsure = false;
    while (unsure || !same(job.saved, job.wanted)) {
      const next = job.wanted;
      try {
        if (next) await this.api.scoreAnswer(chatId, messageId, next);
        else await this.api.removeAnswerScore(chatId, messageId);
        job.saved = next;
        unsure = false;
      } catch {
        if (same(next, job.wanted)) {
          this.#jobs.delete(messageId);
          this.show(messageId, job.saved, true);
          return;
        }
        unsure = true;
      }
    }
    job.endedAt = this.now();
  }
}
