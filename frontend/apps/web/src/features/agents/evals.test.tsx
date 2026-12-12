import { describe, expect, test } from "bun:test";
import type {
  AgentDto,
  AgentEvalCaseDto,
  AgentEvalRunDto,
  AgentEvalsResponse,
} from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { apiWithFetch } from "../../lib/api";
import { errorEnvelope } from "../../lib/testing";
import { EvalCaseForm, caseFormProblem } from "./EvalCaseForm";
import { EvalsPane } from "./EvalsPane";
import { type TestEntry, TestMessage, testHistory } from "./TestPanel";
import {
  type ExchangeEntry,
  MAX_HISTORY_CHARS,
  callEstimate,
  callEstimateCopy,
  checksSummary,
  evalGateBlocked,
  parseCriteria,
  prefillFromExchange,
  publishCheckCopy,
  trimHistory,
} from "./evalModel";

const offline = apiWithFetch(async () => errorEnvelope(500, "x", "x"));
const noop = () => undefined;
const AGENT_ID = "0193b5c2-0000-7000-8000-00000000e001";

function testCase(over: Partial<AgentEvalCaseDto> = {}): AgentEvalCaseDto {
  return {
    id: "case-1",
    agentId: AGENT_ID,
    name: "Bandung hours",
    prompt: "Jam buka cabang Bandung?",
    history: [],
    criteria: ["Gives the hours", "No discount promised"],
    referenceAnswer: null,
    source: "manual",
    expectedContains: [],
    forbiddenContains: [],
    expectedTools: [],
    createdAt: "2026-12-01T00:00:00.000Z",
    updatedAt: "2026-12-01T00:00:00.000Z",
    ...over,
  };
}

function run(over: Partial<AgentEvalRunDto> = {}): AgentEvalRunDto {
  return {
    id: "run-1",
    agentId: AGENT_ID,
    draftRevision: 4,
    status: "failed",
    detailsHidden: false,
    passedCount: 0,
    totalCount: 1,
    trials: 3,
    completedTrials: 3,
    totalTrials: 3,
    passRate: 2 / 3,
    judgeModel: "judge-x",
    errorCode: null,
    durationMs: 5400,
    createdAt: "2026-12-01T00:00:00.000Z",
    startedAt: "2026-12-01T00:00:00.000Z",
    finishedAt: "2026-12-01T00:00:05.400Z",
    results: [],
    ...over,
  };
}

function evals(over: Partial<AgentEvalsResponse> = {}): AgentEvalsResponse {
  return {
    cases: [testCase()],
    recentRuns: [],
    activeRun: null,
    publishCheck: { satisfied: false, reason: "no_run" },
    currentDraftRevision: 4,
    gateRequired: true,
    ...over,
  };
}

function agent(): AgentDto {
  return {
    id: AGENT_ID,
    name: "Store helper",
    description: "",
    intendedPurpose: "Support",
    modelId: "prime",
    systemPrompt: "",
    openingQuestions: [],
    kbIds: [],
    toolIds: [],
    pipelineIds: [],
    citeSources: false,
    onlyFromSources: false,
    riskTier: "low",
    memoryEnabled: false,
    answerLength: "balanced",
    refusedTopics: "",
    status: "draft",
    version: 0,
    publishedVersionId: null,
    draftRevision: 4,
    hasUnpublishedChanges: true,
    ownedByMe: true,
    createdAt: "2026-12-01T00:00:00.000Z",
  };
}

const user = (text: string): ExchangeEntry => ({ role: "user", text });
const reply = (text: string, over: Partial<ExchangeEntry> = {}): ExchangeEntry => ({
  role: "agent",
  text,
  ...over,
});

describe("saving a Test panel exchange as a test case", () => {
  test("prefills the question, earlier finished turns, the reply and the tools", () => {
    const log = [
      user("Halo"),
      reply("Halo! Ada yang bisa dibantu?"),
      user("ignored"),
      reply("half", { stopped: true }),
      user("Jam buka cabang Bandung?\nSekalian alamatnya"),
      reply("Buka 08.00–21.00.", { toolCalls: [{ name: "kb_search" }, { name: "kb_search" }] }),
    ];
    const p = prefillFromExchange(log, 5);
    expect(p?.name).toBe("Jam buka cabang Bandung?");
    expect(p?.prompt).toBe("Jam buka cabang Bandung?\nSekalian alamatnya");
    expect(p?.history).toEqual([
      { role: "user", content: "Halo" },
      { role: "assistant", content: "Halo! Ada yang bisa dibantu?" },
    ]);
    expect(p?.referenceAnswer).toBe("Buka 08.00–21.00.");
    expect(p?.tools).toEqual(["kb_search"]);
  });

  test("only finished replies can be saved", () => {
    expect(prefillFromExchange([user("q"), reply("a", { stopped: true })], 1)).toBeNull();
    expect(prefillFromExchange([user("q"), reply("a", { failed: true })], 1)).toBeNull();
    expect(prefillFromExchange([user("q"), reply("a", { pending: true })], 1)).toBeNull();
    const withdrawn = reply("a", { retracted: { reasonCode: "pii_output" } });
    expect(prefillFromExchange([user("q"), withdrawn], 1)).toBeNull();
  });

  test("history keeps the newest whole pairs inside the turn and character limits", () => {
    const pairs = Array.from({ length: 8 }, (_, i) => [
      { role: "user", content: `q${i}` },
      { role: "assistant", content: `a${i}` },
    ]).flat();
    const kept = trimHistory(pairs);
    expect(kept).toHaveLength(10);
    expect(kept[0]?.content).toBe("q3");
    const big = [
      { role: "user", content: "x".repeat(MAX_HISTORY_CHARS) },
      { role: "assistant", content: "y" },
      { role: "user", content: "recent" },
      { role: "assistant", content: "reply" },
    ];
    expect(trimHistory(big).map((t) => t.content)).toEqual(["recent", "reply"]);
  });

  test("the Test panel's own replay history skips stopped replies", () => {
    const log: TestEntry[] = [
      { id: 0, role: "user", text: "a" },
      { id: 1, role: "agent", text: "partial", stopped: true },
      { id: 2, role: "user", text: "b" },
      { id: 3, role: "agent", text: "done" },
    ];
    expect(testHistory(log)).toEqual([
      { role: "user", content: "b" },
      { role: "assistant", content: "done" },
    ]);
  });
});

describe("test case rules", () => {
  const fields = {
    name: "n",
    prompt: "p",
    criteria: "",
    reference: "",
    expected: "",
    forbidden: "",
    tools: "",
    sameTools: false,
  };

  test("a case needs at least one check", () => {
    expect(caseFormProblem(fields, [])).toContain("Describe what a good answer does");
    expect(caseFormProblem({ ...fields, criteria: "  \n Gives hours \n" }, [])).toBeNull();
    expect(caseFormProblem({ ...fields, forbidden: "diskon" }, [])).toBeNull();
    expect(caseFormProblem({ ...fields, sameTools: true }, ["kb_search"])).toBeNull();
  });

  test("criteria limits match the server", () => {
    const eleven = Array.from({ length: 11 }, (_, i) => `c${i}`).join("\n");
    expect(caseFormProblem({ ...fields, criteria: eleven }, [])).toContain("10 lines");
    expect(caseFormProblem({ ...fields, criteria: "x".repeat(301) }, [])).toContain("300");
    expect(parseCriteria("a\r\n\r\n b \rc")).toEqual(["a", "b", "c"]);
  });

  test("summaries and estimates", () => {
    expect(checksSummary(testCase())).toBe("2 checks");
    expect(checksSummary(testCase({ criteria: [], expectedTools: ["kb_search"] }))).toBe(
      "1 advanced",
    );
    expect(checksSummary(testCase({ criteria: [] }))).toBe("No checks");
    const est = callEstimate([testCase(), testCase({ id: "c2", criteria: [] })], 3);
    expect(est).toEqual({ replies: 6, judged: 3 });
    expect(callEstimateCopy(est)).toBe("≈ 6 agent replies + 3 judge checks");
  });
});

describe("publish check", () => {
  test("copy follows the server's reason, and unsaved edits come first", () => {
    expect(publishCheckCopy({ satisfied: true, reason: "ok" }, false).title).toBe(
      "Passed on this draft",
    );
    expect(publishCheckCopy({ satisfied: true, reason: "ok" }, true).title).toBe(
      "Save your edits first",
    );
    expect(publishCheckCopy({ satisfied: false, reason: "suite_changed" }, false).title).toBe(
      "Test cases changed",
    );
    expect(publishCheckCopy({ satisfied: false, reason: "no_cases" }, true).title).toBe(
      "No publish check",
    );
  });

  test("publish is blocked unless the server's check holds for the saved draft", () => {
    const ok = evals({ publishCheck: { satisfied: true, reason: "ok" } });
    expect(evalGateBlocked(ok, false, 4)).toBe(false);
    expect(evalGateBlocked(ok, true, 4)).toBe(true);
    expect(evalGateBlocked(ok, false, 5)).toBe(true);
    expect(evalGateBlocked(evals(), false, 4)).toBe(true);
    expect(evalGateBlocked(evals({ gateRequired: false }), false, 4)).toBe(false);
    expect(evalGateBlocked(null, true, 4)).toBe(false);
  });
});

describe("Evals tab", () => {
  test("an active run shows progress and Cancel instead of Run", () => {
    const html = renderToStaticMarkup(
      <EvalsPane
        api={offline}
        agent={agent()}
        hasUnsaved={false}
        initialEvals={evals({
          activeRun: run({ status: "running", completedTrials: 3, totalTrials: 9 }),
        })}
      />,
    );
    expect(html).toContain("Running · 3 / 9 trials");
    expect(html).toContain("Cancel");
    expect(html).toContain("Run in progress");
    expect(html).not.toMatch(/<button[^>]*>(<svg.*?<\/svg>)?Run tests<\/button>/);
  });

  test("results show the pass rate, Flaky, the judge's reasons and who judged", () => {
    const latest = run({
      results: [
        {
          caseId: "case-1",
          name: "Bandung hours",
          result: "passed",
          passes: 2,
          failures: 1,
          errors: 0,
          flaky: true,
          trials: [
            {
              status: "failed",
              failureReasons: [],
              criteria: [{ index: 1, met: false, reason: "Promised a 10% discount" }],
              toolsCalled: ["lookup"],
              toolStatuses: [{ name: "lookup", status: "approval_required" }],
              replyPreview: "Diskon 10%!",
              elapsedMs: 1800,
            },
          ],
        },
      ],
    });
    const html = renderToStaticMarkup(
      <EvalsPane
        api={offline}
        agent={agent()}
        hasUnsaved={false}
        initialEvals={evals({ recentRuns: [latest] })}
      />,
    );
    expect(html).toContain("2/3");
    expect(html).toContain("Flaky");
    expect(html).toContain("Promised a 10% discount");
    expect(html).toContain("Judged by judge-x");
    expect(html).toContain("needs approval");
    expect(html).not.toContain("Only the person who ran this");
  });

  test("a run by someone else says why its replies and notes are missing", () => {
    const latest = run({
      detailsHidden: true,
      results: [
        {
          caseId: "case-1",
          name: "Bandung hours",
          result: "failed",
          passes: 0,
          failures: 1,
          errors: 0,
          flaky: false,
          trials: [
            {
              status: "failed",
              failureReasons: [],
              criteria: [{ index: 1, met: false, reason: "" }],
              toolsCalled: [],
              toolStatuses: [],
              replyPreview: "",
              elapsedMs: 1800,
            },
          ],
        },
      ],
    });
    const html = renderToStaticMarkup(
      <EvalsPane
        api={offline}
        agent={agent()}
        hasUnsaved={false}
        initialEvals={evals({ recentRuns: [latest] })}
      />,
    );
    expect(html).toContain("Only the person who ran this can see replies and notes.");
    expect(html).toContain("Point 1");
  });

  test("a legacy case with no checks is flagged", () => {
    const html = renderToStaticMarkup(
      <EvalsPane
        api={offline}
        agent={agent()}
        hasUnsaved={false}
        initialEvals={evals({ cases: [testCase({ criteria: [] })] })}
      />,
    );
    expect(html).toContain("No checks");
  });

  test("the save-from-Test form arrives filled in", () => {
    const html = renderToStaticMarkup(
      <EvalCaseForm
        api={offline}
        agentId={AGENT_ID}
        mode={{
          kind: "prefill",
          prefill: {
            name: "Bandung hours",
            prompt: "Jam buka?",
            history: [
              { role: "user", content: "Halo" },
              { role: "assistant", content: "Halo!" },
            ],
            referenceAnswer: "Buka 08.00.",
            tools: ["kb_search"],
          },
        }}
        onSaved={noop}
        onCancel={noop}
      />,
    );
    expect(html).toContain("Includes 2 earlier messages");
    expect(html).toContain("Buka 08.00.");
    expect(html).toContain("Must call the same tools");
    expect(html).toContain("What a good answer does");
  });
});

describe("Test panel save action", () => {
  const entry: TestEntry = { id: 1, role: "agent", text: "Buka 08.00." };
  const save = (over = {}) => ({
    state: "idle" as const,
    atLimit: false,
    onStart: noop,
    form: null,
    ...over,
  });

  test("finished replies offer Save as test case, disabled at the limit", () => {
    expect(renderToStaticMarkup(<TestMessage entry={entry} save={save()} />)).toContain(
      "Save as test case",
    );
    const full = renderToStaticMarkup(<TestMessage entry={entry} save={save({ atLimit: true })} />);
    expect(full).toMatch(/<button[^>]*disabled[^>]*>Save as test case/);
  });

  test("a saved reply says so and links to the saved tests", () => {
    const html = renderToStaticMarkup(
      <TestMessage entry={entry} save={save({ state: "saved", onOpenEvals: noop })} />,
    );
    expect(html).toContain("</svg>Saved");
    expect(html).toContain("View tests");
  });
});
