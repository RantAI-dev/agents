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

interface Job {
  saved: Score;
  wanted: Score;
  /** How many choices were made; tells a new choice from an equal earlier one. */
  choices: number;
  writing: boolean;
  /** When a write last succeeded: a chat asked for before that may not know `saved`. */
  savedAt?: number | undefined;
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
    const before = this.#jobs.get(messageId);
    if (before?.writing) {
      before.wanted = score;
      before.choices += 1;
      return;
    }
    const job: Job = {
      saved: shown,
      wanted: score,
      choices: 1,
      writing: true,
      savedAt: before?.savedAt,
    };
    this.#jobs.set(messageId, job);
    void this.#save(chatId, messageId, job);
  }

  /** The score a chat asked for at `askedAt` may have missed; `undefined` when it missed none. */
  newer(messageId: string, askedAt: number): Score | undefined {
    const job = this.#jobs.get(messageId);
    if (job?.writing) return job.wanted;
    return job?.savedAt !== undefined && job.savedAt >= askedAt ? job.saved : undefined;
  }

  async #save(chatId: string, messageId: string, job: Job) {
    // A write that failed may still have arrived, so the choice after it is always sent.
    let unsure = false;
    while (unsure || !same(job.saved, job.wanted)) {
      const { wanted: next, choices } = job;
      try {
        if (next) await this.api.scoreAnswer(chatId, messageId, next);
        else await this.api.removeAnswerScore(chatId, messageId);
        job.saved = next;
        job.savedAt = this.now();
        unsure = false;
      } catch {
        unsure = true;
        if (choices === job.choices) {
          job.writing = false;
          this.show(messageId, job.saved, true);
          return;
        }
      }
    }
    job.writing = false;
  }
}
