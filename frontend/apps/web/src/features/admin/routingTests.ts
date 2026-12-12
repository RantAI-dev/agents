// Pure rules behind Admin → AI policy → Routing → Test routing: who a test can expect, how results
// read, and when two runs may be compared. The server decides every outcome.
import type {
  AgentDto,
  RoutingExpected,
  RoutingPreview,
  RoutingResult,
  RoutingTestCase,
  RoutingTestRun,
} from "@rantai/api-client";
import type { BadgeTone } from "@rantai/ui";
import { DEFAULT_JUST_CHAT_PURPOSE } from "../agents/agentDraft";

export const MAX_BULK = 50;
export const MAX_MESSAGE = 2000;

/** The picker value that stands for "no specialist: the default agent answers". */
export const DEFAULT_CHOICE = "default";

export interface DefaultAgent {
  id: string | null;
  name: string;
}

/** The workspace's fallback agent: the one the policy names, or the built-in Just Chat. */
export function defaultAgentOf(
  agents: readonly AgentDto[],
  configured?: string | null,
): DefaultAgent {
  const found = configured
    ? agents.find((a) => a.id === configured)
    : agents.find((a) => a.intendedPurpose === DEFAULT_JUST_CHAT_PURPOSE);
  return { id: found?.id ?? configured ?? null, name: found?.name ?? "Just Chat" };
}

/** Agents a test may expect: what Auto can pick, with the default first. */
export function expectedChoices(agents: readonly AgentDto[], fallback: DefaultAgent) {
  return [
    { value: DEFAULT_CHOICE, label: fallback.name, hint: "Default, when no agent fits" },
    ...agents
      .filter((a) => a.publishedVersionId && a.routable && a.id !== fallback.id)
      .map((a) => ({ value: a.id, label: a.name })),
  ];
}

export function toExpected(choice: string): RoutingExpected {
  return choice === DEFAULT_CHOICE ? { kind: "default" } : { kind: "agent", agentId: choice };
}

export function choiceOf(expected: RoutingExpected): string {
  return expected.kind === "agent" ? (expected.agentId ?? "") : DEFAULT_CHOICE;
}

export const HIDDEN_AGENT = "Unavailable agent";

/** The agent a result landed on, in words. */
export function pickedName(result: RoutingResult, fallback: DefaultAgent): string {
  if (!result.pickedAgentId) return "No agent";
  if (result.pickedAgentName) return result.pickedAgentName;
  return result.pickedAgentId === fallback.id ? fallback.name : HIDDEN_AGENT;
}

export function percent(value: number | null | undefined): string {
  return value === null || value === undefined ? "–" : `${Math.round(value * 100)}%`;
}

export interface TryCopy {
  headline: string;
  detail: string;
}

/** What a tried message did, as one sentence and one quieter line. */
export function tryCopy(result: RoutingResult, fallback: DefaultAgent): TryCopy {
  if (result.blocked) {
    return {
      headline: "Blocked",
      detail: "Your AI policy refuses this message, so no agent answers.",
    };
  }
  if (!result.pickedAgentId) {
    return {
      headline: "The router didn't answer",
      detail: `In a chat, ${fallback.name} would reply. Try again in a moment.`,
    };
  }
  const next = result.runnerUpAgentId
    ? `Next: ${result.runnerUpAgentName ?? HIDDEN_AGENT}, ${percent(result.runnerUpConfidence)}`
    : "";
  if (result.pickedAgentId === fallback.id) {
    return {
      headline: `${fallback.name} answers`,
      detail: next ? `No agent was a clear fit. ${next}` : "No agent was a clear fit.",
    };
  }
  return {
    headline: `${pickedName(result, fallback)} answers`,
    detail: [`${percent(result.confidence)} sure`, next].filter(Boolean).join(" · "),
  };
}

export interface ResultCopy {
  tone: BadgeTone;
  label: string;
}

export function resultCopy(
  result: RoutingResult | null | undefined,
  fallback: DefaultAgent,
): ResultCopy {
  switch (result?.outcome) {
    case "passed":
      return { tone: "success", label: "Passed" };
    case "wrong_agent":
      return { tone: "danger", label: `Went to ${pickedName(result, fallback)}` };
    case "blocked":
      return { tone: "danger", label: "Blocked by policy" };
    case "no_answer":
      return { tone: "warning", label: "No answer" };
    case "unavailable":
      return { tone: "warning", label: "Agent not available" };
    default:
      return { tone: "neutral", label: "Not run" };
  }
}

/** Why a wrong pick happened, when the result can tell. */
export function resultNote(result: RoutingResult | null | undefined): string | null {
  if (result?.outcome === "wrong_agent" && result.shortlisted === false) {
    return "The right agent wasn't on the router's shortlist. Example prompts that use these words help.";
  }
  if (result?.outcome === "unavailable") {
    return "The agent is unpublished, not open to Auto, or not shared with you.";
  }
  return null;
}

export interface CaseGroup {
  key: string;
  name: string;
  cases: RoutingTestCase[];
  passed: number;
  graded: number;
}

/** Tests by expected agent, default last, so a weak agent stands out. */
export function groupCases(cases: readonly RoutingTestCase[], fallback: DefaultAgent): CaseGroup[] {
  const groups = new Map<string, CaseGroup>();
  for (const c of cases) {
    const key = choiceOf(c.expected);
    const name =
      key === DEFAULT_CHOICE
        ? fallback.name
        : key === ""
          ? "Deleted agent"
          : (c.expectedAgentName ?? HIDDEN_AGENT);
    const group = groups.get(key) ?? { key, name, cases: [], passed: 0, graded: 0 };
    group.cases.push(c);
    const outcome = c.latestResult?.outcome;
    if (outcome && outcome !== "unavailable") group.graded += 1;
    if (outcome === "passed") group.passed += 1;
    groups.set(key, group);
  }
  return [...groups.values()].sort(
    (a, b) =>
      Number(a.key === DEFAULT_CHOICE) - Number(b.key === DEFAULT_CHOICE) ||
      a.name.localeCompare(b.name),
  );
}

export interface MixUp {
  expected: string;
  picked: string;
  count: number;
}

/** The most common "should be A, went to B" pairs, worst first. */
export function mixUps(
  cases: readonly RoutingTestCase[],
  fallback: DefaultAgent,
  limit = 3,
): MixUp[] {
  const pairs = new Map<string, MixUp>();
  for (const group of groupCases(cases, fallback)) {
    for (const c of group.cases) {
      if (c.latestResult?.outcome !== "wrong_agent") continue;
      const key = `${group.key}>${c.latestResult.pickedAgentId ?? ""}`;
      const pair = pairs.get(key) ?? {
        expected: group.name,
        picked: pickedName(c.latestResult, fallback),
        count: 0,
      };
      pair.count += 1;
      pairs.set(key, pair);
    }
  }
  return [...pairs.values()].sort((a, b) => b.count - a.count).slice(0, limit);
}

export function isActive<T extends { status: string }>(run: T | undefined): run is T {
  return run?.status === "queued" || run?.status === "running";
}

export function isGraded(run: RoutingTestRun): boolean {
  return run.status === "passed" || run.status === "failed";
}

/**
 * The change in points since the newest earlier run that asked the same tests of the same router,
 * or null when no such run exists: any other pair of numbers would mislead.
 */
export function runChange(latest: RoutingTestRun, runs: readonly RoutingTestRun[]): number | null {
  if (typeof latest.passRate !== "number" || !latest.answeredModel) return null;
  const start = runs.findIndex((r) => r.id === latest.id);
  const previous = runs
    .slice(start + 1)
    .find(
      (r) =>
        isGraded(r) &&
        typeof r.passRate === "number" &&
        r.suiteSha256 === latest.suiteSha256 &&
        r.answeredEngine === latest.answeredEngine &&
        r.answeredModel === latest.answeredModel,
    );
  if (!previous || typeof previous.passRate !== "number") return null;
  return Math.round(latest.passRate * 100) - Math.round(previous.passRate * 100);
}

export function changeCopy(points: number | null): string | null {
  if (points === null) return null;
  if (points === 0) return "Same as the last run of these tests";
  const size = Math.abs(points);
  return `${size} ${size === 1 ? "point" : "points"} ${points > 0 ? "better" : "worse"} than the last run`;
}

export function runErrorCopy(code: string | null | undefined): string {
  switch (code) {
    case "worker_interrupted":
      return "The run was interrupted. Run the tests again.";
    case "access_changed":
      return "The person who started this run lost access, so it stopped.";
    case "unavailable":
      return "That router isn't set up on this server anymore.";
    case null:
    case undefined:
      return "None of these tests could run. Check that their agents are published and open to Auto.";
    default:
      return "The run didn't finish. Run the tests again.";
  }
}

export interface ParsedLines {
  messages: string[];
  problem: string | null;
}

/** One message per line; blank lines and repeats are dropped before anything is sent. */
export function parseLines(text: string): ParsedLines {
  const seen = new Set<string>();
  const messages: string[] = [];
  for (const line of text.split(/\r?\n/)) {
    const message = line.trim();
    const key = message.toLowerCase();
    if (!message || seen.has(key)) continue;
    seen.add(key);
    messages.push(message);
  }
  if (messages.length > MAX_BULK) {
    return { messages, problem: `Add at most ${MAX_BULK} at a time. You have ${messages.length}.` };
  }
  if (messages.some((m) => m.length > MAX_MESSAGE)) {
    return { messages, problem: `Each message can be up to ${MAX_MESSAGE} characters.` };
  }
  return { messages, problem: null };
}

export const MAX_EXAMPLE = 200;

/** A miss an example can teach: a real agent should have answered, and another one did. */
export function canFix(test: RoutingTestCase): boolean {
  return (
    test.latestResult?.outcome === "wrong_agent" &&
    test.expected.kind === "agent" &&
    Boolean(test.expected.agentId && test.expectedAgentName)
  );
}

/** What the example does to the message it came from. */
export function sourceCopy(preview: RoutingPreview, fallback: DefaultAgent): ResultCopy | null {
  const after = preview.source?.after;
  if (!after) return null;
  if (after.outcome === "passed") {
    return { tone: "success", label: `This message goes to ${preview.agentName ?? "that agent"}` };
  }
  if (after.outcome === "wrong_agent") {
    return { tone: "warning", label: `This message still goes to ${pickedName(after, fallback)}` };
  }
  return { tone: "warning", label: "The router didn't answer this message. Check again." };
}

/** What it does to every other saved test, in one line. */
export function previewCopy(preview: RoutingPreview): ResultCopy {
  const summary = preview.summary;
  if (!summary || summary.checked === 0) {
    const label = uncheckedCopy(preview)
      ? "No other test could be compared."
      : "No other tests to compare. Save a few more to catch mix-ups.";
    return { tone: "neutral", label };
  }
  const tests = `${summary.checked} other ${summary.checked === 1 ? "test" : "tests"}`;
  if (summary.broken > 0) {
    const also = summary.fixed > 0 ? ` and fixes ${summary.fixed}` : "";
    return { tone: "danger", label: `Breaks ${summary.broken}${also} of ${tests}` };
  }
  return summary.fixed > 0
    ? { tone: "success", label: `Fixes ${summary.fixed} of ${tests}, breaks none` }
    : { tone: "success", label: `No change in ${tests}` };
}

/** The tests a preview could not compare, or null when it compared them all. */
export function uncheckedCopy(preview: RoutingPreview): string | null {
  const skipped = (preview.summary?.silent ?? 0) + (preview.summary?.unavailable ?? 0);
  if (skipped === 0) return null;
  return `${skipped} ${skipped === 1 ? "test" : "tests"} got no answer, so ${skipped === 1 ? "it isn't" : "they aren't"} counted.`;
}
