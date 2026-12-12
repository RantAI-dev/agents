import type {
  AgentEvalCaseDto,
  AgentEvalRunDto,
  AgentEvalsResponse,
  EvalCaseOutcomeDto,
  EvalHistoryTurnDto,
  PublishCheckDto,
} from "@rantai/api-client";
import type { BadgeTone } from "@rantai/ui";

// Server-side limits (agent_eval_grading.rs, agent_evals.rs); the server re-checks every one.
export const MAX_EVAL_CASES = 30;
export const MAX_CASE_NAME = 200;
export const MAX_CASE_PROMPT = 4000;
export const MAX_HISTORY_TURNS = 10;
export const MAX_HISTORY_CHARS = 8000;
export const MAX_CRITERIA = 10;
export const MAX_CRITERION_CHARS = 300;
export const MAX_REFERENCE_CHARS = 4000;

export type Trials = 1 | 3 | 5;
export const TRIAL_OPTIONS = [
  { value: "1", label: "Quick (1)" },
  { value: "3", label: "Standard (3)" },
  { value: "5", label: "Thorough (5)" },
] as const;

/** One criterion per line; blank lines and surrounding spaces are not criteria. */
export function parseCriteria(text: string): string[] {
  return text
    .split(/\r\n|\r|\n/)
    .map((line) => line.trim())
    .filter(Boolean);
}

/** Comma-separated advanced checks, as the API stores them. */
export function splitCsv(raw: string): string[] {
  return raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
}

export function isActiveRun(run: AgentEvalRunDto | null | undefined): boolean {
  return run?.status === "queued" || run?.status === "running";
}

export function advancedCount(c: AgentEvalCaseDto): number {
  return c.expectedContains.length + c.forbiddenContains.length + c.expectedTools.length;
}

/** "3 checks · 2 advanced", or "No checks" for a legacy case that can never fail. */
export function checksSummary(c: AgentEvalCaseDto): string {
  const criteria = c.criteria.length;
  const advanced = advancedCount(c);
  if (criteria + advanced === 0) return "No checks";
  const parts: string[] = [];
  if (criteria > 0) parts.push(`${criteria} ${criteria === 1 ? "check" : "checks"}`);
  if (advanced > 0) parts.push(`${advanced} advanced`);
  return parts.join(" · ");
}

/** What one run will cost in model calls: an agent reply per trial, a judge check per trial with criteria. */
export function callEstimate(
  cases: readonly AgentEvalCaseDto[],
  trials: Trials,
): { replies: number; judged: number } {
  const judgedCases = cases.filter((c) => c.criteria.length > 0).length;
  return { replies: cases.length * trials, judged: judgedCases * trials };
}

export function callEstimateCopy(estimate: { replies: number; judged: number }): string {
  const replies = `≈ ${estimate.replies} agent ${estimate.replies === 1 ? "reply" : "replies"}`;
  if (estimate.judged === 0) return replies;
  return `${replies} + ${estimate.judged} judge ${estimate.judged === 1 ? "check" : "checks"}`;
}

/** Graded trials only: errors are not evidence either way. */
export function caseRate(r: EvalCaseOutcomeDto): string {
  return `${r.passes}/${r.passes + r.failures}`;
}

export function resultTone(result: string): BadgeTone {
  if (result === "passed") return "success";
  if (result === "failed") return "danger";
  return "warning";
}

export function resultLabel(result: string): string {
  if (result === "passed") return "Passed";
  if (result === "failed") return "Failed";
  if (result === "cancelled") return "Cancelled";
  return "Error";
}

export interface CheckCopy {
  tone: BadgeTone;
  title: string;
  detail: string;
}

/** The Publish check in the owner's words, from the server's reason plus unsaved local edits. */
export function publishCheckCopy(check: PublishCheckDto, dirty: boolean): CheckCopy {
  if (check.reason === "no_cases") {
    return {
      tone: "neutral",
      title: "No publish check",
      detail: "Add test cases to check every draft before it goes live.",
    };
  }
  if (dirty) {
    return {
      tone: "warning",
      title: "Save your edits first",
      detail: "Evals run on the saved draft.",
    };
  }
  switch (check.reason) {
    case "ok":
      return {
        tone: "success",
        title: "Passed on this draft",
        detail: "The latest run on this draft passed.",
      };
    case "suite_changed":
      return {
        tone: "warning",
        title: "Test cases changed",
        detail: "Run again so the check covers the current cases.",
      };
    case "latest_failed":
      return {
        tone: "danger",
        title: "Last run didn't pass",
        detail: "Fix the agent or the cases, then run again.",
      };
    case "unsaved":
      return {
        tone: "warning",
        title: "Draft changed since the last run",
        detail: "Run again on this draft.",
      };
    default:
      return {
        tone: "warning",
        title: "Run the tests on this draft",
        detail: "Publishing needs a passing run on the saved draft.",
      };
  }
}

/** Publish stays blocked until the server says the check holds for the saved draft. */
export function evalGateBlocked(
  evals: AgentEvalsResponse | null,
  dirty: boolean,
  draftRevision: number | null | undefined,
): boolean {
  if (!evals?.gateRequired) return false;
  if (dirty || !evals.publishCheck.satisfied) return true;
  return draftRevision != null && evals.currentDraftRevision !== draftRevision;
}

const RUN_ERRORS: Record<string, string> = {
  worker_interrupted: "The run stopped before it finished. Run again.",
  access_changed: "Your access to this agent changed during the run.",
  agent_deleted: "This agent was deleted during the run.",
  no_cases: "There were no test cases left to run.",
};

export function runErrorCopy(code: string | null | undefined): string | null {
  if (!code) return null;
  return RUN_ERRORS[code] ?? "The run couldn't finish. Run again.";
}

/** The slice of a Test panel turn a saved case needs; kept structural to avoid an import cycle. */
export interface ExchangeEntry {
  role: "user" | "agent";
  text: string;
  failed?: boolean;
  stopped?: boolean;
  pending?: boolean;
  retracted?: object | null;
  toolCalls?: readonly { name: string }[];
}

export interface CasePrefill {
  name: string;
  prompt: string;
  history: EvalHistoryTurnDto[];
  referenceAnswer: string;
  tools: string[];
}

export function isFinishedReply(entry: ExchangeEntry | undefined): boolean {
  return Boolean(
    entry &&
      entry.role === "agent" &&
      entry.text &&
      !entry.failed &&
      !entry.stopped &&
      !entry.retracted &&
      !entry.pending,
  );
}

/** Completed user→agent pairs, oldest first, as API history turns. */
export function completedTurns(log: readonly ExchangeEntry[]): EvalHistoryTurnDto[] {
  const out: EvalHistoryTurnDto[] = [];
  log.forEach((m, i) => {
    const reply = log[i + 1];
    if (m.role !== "user" || !isFinishedReply(reply) || !reply) return;
    out.push({ role: "user", content: m.text }, { role: "assistant", content: reply.text });
  });
  return out;
}

/** Keeps whole recent pairs within the turn and character limits. */
export function trimHistory(turns: readonly EvalHistoryTurnDto[]): EvalHistoryTurnDto[] {
  let kept = turns.slice(-MAX_HISTORY_TURNS);
  const chars = (t: readonly EvalHistoryTurnDto[]) => t.reduce((n, x) => n + x.content.length, 0);
  while (kept.length > 0 && chars(kept) > MAX_HISTORY_CHARS) kept = kept.slice(2);
  return kept;
}

/** A test case drafted from the Test panel exchange that ends at `replyIndex`. */
export function prefillFromExchange(
  log: readonly ExchangeEntry[],
  replyIndex: number,
): CasePrefill | null {
  const reply = log[replyIndex];
  const question = log[replyIndex - 1];
  if (!isFinishedReply(reply) || !reply || question?.role !== "user") return null;
  const firstLine = question.text.trim().split(/\r\n|\r|\n/)[0] ?? "";
  return {
    name: firstLine.length > 60 ? `${firstLine.slice(0, 59).trimEnd()}…` : firstLine,
    prompt: question.text.trim().slice(0, MAX_CASE_PROMPT),
    history: trimHistory(completedTurns(log.slice(0, replyIndex - 1))),
    referenceAnswer: reply.text.slice(0, MAX_REFERENCE_CHARS),
    tools: Array.from(new Set((reply.toolCalls ?? []).map((c) => c.name))),
  };
}
