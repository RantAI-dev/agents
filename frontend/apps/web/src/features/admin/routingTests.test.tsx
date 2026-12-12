import { describe, expect, test } from "bun:test";
import {
  type AgentDto,
  ApiRequestError,
  type RoutingPreview,
  type RoutingResult,
  type RoutingTestCase,
  type RoutingTestRun,
} from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import type { RantaiApi } from "../../lib/api";
import { isNewestAnswer } from "../workspace/SwitchAgent";
import type { ThreadMessage } from "../workspace/chatThread";
import {
  canFix,
  defaultAgentOf,
  expectedChoices,
  groupCases,
  mixUps,
  parseLines,
  previewCopy,
  resultCopy,
  resultNote,
  runChange,
  sourceCopy,
  tryCopy,
  uncheckedCopy,
} from "./routingTests";
import { testFailure } from "./routingTestsApi";
import { PreviewResult } from "./sections/RoutingFix";
import { RoutingRunSummary } from "./sections/RoutingRunSummary";
import { RoutingTestsList } from "./sections/RoutingTestsList";

const FALLBACK = { id: "jc", name: "Just Chat" };

const agent = (id: string, name: string, extra: Partial<AgentDto> = {}) =>
  ({ id, name, publishedVersionId: "v", routable: true, ...extra }) as AgentDto;

const result = (extra: Partial<RoutingResult> = {}): RoutingResult =>
  ({
    caseId: "c",
    outcome: "passed",
    pickedAgentId: "hr",
    pickedAgentName: "HR assistant",
    confidence: 0.82,
    runnerUpAgentId: "pay",
    runnerUpAgentName: "Payroll",
    runnerUpConfidence: 0.11,
    shortlisted: true,
    blocked: false,
    ...extra,
  }) as RoutingResult;

const saved = (id: string, agentId: string | null, latest: RoutingResult | null) =>
  ({
    id,
    message: `message ${id}`,
    expected: agentId ? { kind: "agent", agentId } : { kind: "default", agentId: null },
    expectedAgentName: agentId === "hr" ? "HR assistant" : agentId === "pay" ? "Payroll" : null,
    latestResult: latest,
  }) as RoutingTestCase;

const run = (id: string, extra: Partial<RoutingTestRun> = {}) =>
  ({
    id,
    status: "failed",
    suiteSha256: "s",
    answeredEngine: "llm",
    answeredModel: "m",
    totalCases: 10,
    completedCases: 10,
    passedCases: 8,
    unavailableCases: 0,
    passRate: 0.8,
    results: [],
    ...extra,
  }) as RoutingTestRun;

describe("who a test can expect", () => {
  test("the default comes first; unpublished and non-Auto agents are left out", () => {
    const list = [
      agent("hr", "HR assistant"),
      agent("d", "Draft", { publishedVersionId: null }),
      agent("m", "Manual only", { routable: false }),
    ];
    expect(expectedChoices(list, FALLBACK).map((c) => c.value)).toEqual(["default", "hr"]);
  });

  test("the workspace's own default agent is named and not offered twice", () => {
    const list = [agent("hr", "HR assistant"), agent("pay", "Payroll")];
    const fallback = defaultAgentOf(list, "hr");
    expect(fallback).toEqual({ id: "hr", name: "HR assistant" });
    expect(expectedChoices(list, fallback).map((c) => c.label)).toEqual([
      "HR assistant",
      "Payroll",
    ]);
  });
});

describe("what a tried message reads as", () => {
  test("a pick names the agent, how sure it was, and the runner-up", () => {
    expect(tryCopy(result(), FALLBACK)).toEqual({
      headline: "HR assistant answers",
      detail: "82% sure · Next: Payroll, 11%",
    });
  });

  test("the default, a block and a silent router are three different answers", () => {
    const silent = { pickedAgentId: null, pickedAgentName: null, confidence: null };
    expect(tryCopy(result({ pickedAgentId: "jc" }), FALLBACK).detail).toContain("clear fit");
    expect(tryCopy(result({ ...silent, blocked: true }), FALLBACK).headline).toBe("Blocked");
    expect(tryCopy(result(silent), FALLBACK).headline).toBe("The router didn't answer");
  });

  test("a miss off the shortlist says so; an ordinary miss does not", () => {
    const miss = result({ outcome: "wrong_agent" });
    expect(resultCopy(miss, FALLBACK)).toEqual({ tone: "danger", label: "Went to HR assistant" });
    expect(resultNote(miss)).toBeNull();
    expect(resultNote({ ...miss, shortlisted: false })).toContain("shortlist");
  });
});

describe("saved tests", () => {
  const wrong = result({ outcome: "wrong_agent" });
  const cases = [
    saved("1", null, null),
    saved("2", "pay", wrong),
    saved("3", "pay", wrong),
    saved("4", "hr", result()),
    saved("5", "hr", result({ outcome: "unavailable" })),
  ];

  test("group by expected agent, default last, and count only what ran", () => {
    expect(groupCases(cases, FALLBACK).map((g) => [g.name, g.passed, g.graded])).toEqual([
      ["HR assistant", 1, 1],
      ["Payroll", 0, 2],
      ["Just Chat", 0, 0],
    ]);
  });

  test("repeated misses between the same two agents add up", () => {
    expect(mixUps(cases, FALLBACK)).toEqual([
      { expected: "Payroll", picked: "HR assistant", count: 2 },
    ]);
  });

  test("only agents with a miss start open", () => {
    const html = renderToStaticMarkup(
      <RoutingTestsList
        api={{} as RantaiApi}
        cases={cases}
        fallback={FALLBACK}
        choices={[]}
        onChanged={() => {}}
        onFix={() => {}}
      />,
    );
    expect(html.match(/<details open="">/g)).toHaveLength(1);
    expect(html).toMatch(/<details open=""><summary><span[^>]*>Payroll/);
  });
});

describe("comparing runs", () => {
  test("only the same tests on the same model are compared", () => {
    const latest = run("3", { passRate: 0.9 });
    expect(runChange(latest, [latest, run("2"), run("1", { passRate: 0.5 })])).toBe(10);
    expect(runChange(latest, [latest, run("2", { suiteSha256: "other" })])).toBeNull();
    expect(runChange(latest, [latest, run("2", { answeredModel: "other" })])).toBeNull();
    expect(runChange(latest, [latest, run("2", { status: "cancelled" })])).toBeNull();
  });

  test("a run no single model answered has nothing to compare with", () => {
    const mixed = run("2", { answeredModel: null });
    expect(runChange(mixed, [mixed, run("1", { answeredModel: null })])).toBeNull();
  });

  test("a failed latest run is explained above the last good score", () => {
    const html = renderToStaticMarkup(
      <RoutingRunSummary
        runs={[run("2", { status: "error", errorCode: "worker_interrupted" }), run("1")]}
        active={null}
        cases={[]}
        fallback={FALLBACK}
        cancelling={false}
        onCancel={() => {}}
      />,
    );
    expect(html).toContain("interrupted");
    expect(html).toContain("80%");
  });
});

describe("adding several", () => {
  test("blank lines and repeats are dropped; too many is refused", () => {
    expect(parseLines(" a \n\nA\nb\r\n")).toEqual({ messages: ["a", "b"], problem: null });
    const many = Array.from({ length: 51 }, (_, i) => `m${i}`).join("\n");
    expect(parseLines(many).problem).toContain("at most 50");
  });

  test("a refused line is pointed at by its number", () => {
    const err = new ApiRequestError({
      status: 422,
      code: "invalid_request",
      message: "Invalid",
      fieldErrors: [{ field: "/messages/2", code: "duplicate", message: "Already a test." }],
    });
    expect(testFailure(err, true)).toBe("Message 3: Already a test.");
    expect(testFailure(err)).toBe("Already a test.");
  });
});

test("switching an older answer is not a correction of the newest one", () => {
  const thread = ["user", "assistant", "user", "assistant"].map(
    (role, i) => ({ id: String(i), role }) as ThreadMessage,
  );
  expect(isNewestAnswer(thread, 3)).toBe(true);
  expect(isNewestAnswer(thread, 1)).toBe(false);
  expect(isNewestAnswer(thread, -1)).toBe(false);
});

describe("improving routing", () => {
  const summary = { checked: 10, fixed: 0, broken: 0, stillWrong: 1, silent: 0, unavailable: 0 };
  const preview = (extra: Partial<RoutingPreview> = {}) =>
    ({
      id: "p",
      status: "passed",
      agentId: "hr",
      agentName: "HR assistant",
      summary,
      source: { before: result({ outcome: "wrong_agent" }), after: result() },
      changes: [],
      errorCode: null,
      ...extra,
    }) as RoutingPreview;

  test("only a message that reached the wrong agent can be taught", () => {
    const wrong = result({ outcome: "wrong_agent" });
    expect(canFix(saved("1", "pay", wrong))).toBe(true);
    expect(canFix(saved("1", null, wrong))).toBe(false);
    expect(canFix(saved("1", "pay", result({ outcome: "no_answer" })))).toBe(false);
    expect(canFix(saved("1", "gone", wrong))).toBe(false);
  });

  test("damage is never hidden behind what the example fixes", () => {
    const copy = previewCopy(preview({ summary: { ...summary, fixed: 3, broken: 1 } }));
    expect(copy).toEqual({ tone: "danger", label: "Breaks 1 and fixes 3 of 10 other tests" });
    expect(previewCopy(preview({ summary: { ...summary, fixed: 2 } })).label).toContain(
      "breaks none",
    );
  });

  test("nothing compared is never shown as safe, and silence is counted out loud", () => {
    const silent = preview({ summary: { ...summary, checked: 0, silent: 4 } });
    expect(previewCopy(silent).tone).toBe("neutral");
    expect(uncheckedCopy(silent)).toContain("4 tests got no answer");
    expect(previewCopy(preview({ summary: { ...summary, checked: 0 } })).label).toContain(
      "Save a few",
    );
  });

  test("an example that does not fix its own message says so", () => {
    const source = { before: result(), after: result({ outcome: "wrong_agent" }) };
    expect(sourceCopy(preview({ source }), FALLBACK)).toEqual({
      tone: "warning",
      label: "This message still goes to HR assistant",
    });
  });

  test("each changed test shows where it went before and after", () => {
    const html = renderToStaticMarkup(
      <PreviewResult
        preview={preview({
          summary: { ...summary, broken: 1 },
          changes: [
            {
              caseId: "9",
              kind: "broken",
              before: result(),
              after: result({ pickedAgentId: "pay", pickedAgentName: "Payroll" }),
            },
          ],
        })}
        cases={[saved("9", "hr", null)]}
        fallback={FALLBACK}
      />,
    );
    expect(html).toContain("message 9");
    expect(html).toContain("HR assistant → Payroll");
  });
});
