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

/**
 * Saves scores. While one is on its way the latest choice for that answer waits: two that overtake
 * each other would leave the server on the older one.
 */
export class ScoreWriter {
  #jobs = new Map<string, { saved: Score; wanted: Score }>();

  constructor(
    private readonly api: ScoreApi,
    private readonly show: (messageId: string, score: Score, failed: boolean) => void,
  ) {}

  /** `shown` is what the answer carried before this choice. */
  set(chatId: string, messageId: string, shown: Score, score: Score): void {
    this.show(messageId, score, false);
    const job = this.#jobs.get(messageId);
    if (job) {
      job.wanted = score;
      return;
    }
    void this.#save(chatId, messageId, { saved: shown, wanted: score });
  }

  async #save(chatId: string, messageId: string, job: { saved: Score; wanted: Score }) {
    this.#jobs.set(messageId, job);
    try {
      while (!same(job.saved, job.wanted)) {
        const next = job.wanted;
        if (next) await this.api.scoreAnswer(chatId, messageId, next);
        else await this.api.removeAnswerScore(chatId, messageId);
        job.saved = next;
      }
    } catch {
      this.show(messageId, job.saved, true);
    }
    this.#jobs.delete(messageId);
  }
}
