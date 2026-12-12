import { describe, expect, test } from "bun:test";
import type { ChatDetailDto, ChatMessageDto, ChatStreamEvent } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { mockApi } from "../../lib/testing";
import { FeedbackSummary } from "../agents/FeedbackPane";
import { ScoreButtons, ScoreReasons } from "./AnswerScore";
import { type Score, ScoreWriter } from "./answerScores";
import {
  type ChatThread,
  emptyThread,
  threadFromDetail,
  threadReducer,
  withScores,
} from "./chatThread";

const noop = () => undefined;
const settle = () => new Promise((done) => setTimeout(done, 0));
const TURN = { userId: "u1", assistantId: "a1" };
const STORED = "stored-answer";

function play(events: ChatStreamEvent[], start: ChatThread = emptyThread()): ChatThread {
  let state = threadReducer(start, { type: "user-sent", turn: TURN, text: "halo" });
  for (const event of events)
    state = threadReducer(state, { type: "stream-event", turn: TURN, event });
  return state;
}

const ROUTE: ChatStreamEvent = {
  type: "route",
  id: null,
  agentId: "a-desk",
  agentName: "Desk",
  step: "named",
  alternateAgentId: null,
};
const DONE: ChatStreamEvent = {
  type: "done",
  id: null,
  userMessageId: "stored-question",
  assistantMessageId: STORED,
};
const answerOf = (thread: ChatThread) => thread.messages.find((m) => m.role === "assistant");

describe("which answers can be scored", () => {
  test("a finished answer by a known agent, under its stored id", () => {
    expect(answerOf(play([ROUTE, DONE]))?.scoreId).toBe(STORED);
    expect(answerOf(play([ROUTE]))?.scoreId).toBeUndefined();
  });

  test("not in Incognito, withdrawn, stopped, or without an agent", () => {
    const retract: ChatStreamEvent = {
      type: "retract",
      id: null,
      reasonCode: "topic_policy",
      slot: 0,
    };
    const text: ChatStreamEvent = { type: "delta", id: null, text: "x" };
    for (const thread of [
      play([ROUTE, DONE], emptyThread(true)),
      play([ROUTE, retract, DONE]),
      play([ROUTE, text, text, { ...DONE, type: "cancelled" }]),
      play([DONE]),
    ]) {
      expect(answerOf(thread)).toBeDefined();
      expect(answerOf(thread)?.scoreId).toBeUndefined();
    }
  });

  test("a saved chat says which, and what was said", () => {
    const message = (id: string, canScore: boolean, score: Score): ChatMessageDto => ({
      id,
      seq: id === "m1" ? 1 : 2,
      role: "assistant",
      content: "x",
      citations: [],
      attachments: [],
      excludeFromMemory: false,
      status: "active",
      canScore,
      score,
      createdAt: "2026-12-12T00:00:00Z",
    });
    const detail = {
      session: { id: "c1", isIncognito: false },
      messages: [
        message("m1", true, { helpful: false, reason: "too_long" }),
        message("m2", false, null),
      ],
    } as unknown as ChatDetailDto;
    const [scored, not] = threadFromDetail(detail).messages;
    expect([scored?.scoreId, scored?.score?.reason]).toEqual(["m1", "too_long"]);
    expect(not?.scoreId).toBeUndefined();
  });

  test("a score lands on its answer only", () => {
    const next = threadReducer(play([ROUTE, DONE]), {
      type: "scored",
      scoreId: STORED,
      score: { helpful: true },
      failed: false,
    });
    expect(next.messages.map((m) => m.score?.helpful)).toEqual([undefined, true]);
  });
});

/** Writes that end when the test says so. */
function writer() {
  const waiting: { sent: string; end: (ok: boolean) => void }[] = [];
  const shown: [Score, boolean][] = [];
  const clock = { now: 0 };
  const write = (sent: string) =>
    new Promise<void>((resolve, reject) => {
      waiting.push({ sent, end: (ok) => (ok ? resolve() : reject(new Error("lost"))) });
    });
  const scores = new ScoreWriter(
    {
      scoreAnswer: (_c, _m, s) => write(s.helpful ? "up" : `down:${s.reason ?? ""}`),
      removeAnswerScore: () => write("none"),
    },
    (_id, score, failed) => shown.push([score, failed]),
    () => clock.now,
  );
  const set = (from: Score, to: Score) => scores.set("c1", "m1", from, to);
  return { waiting, shown, set, scores, clock };
}

describe("saving a score", () => {
  test("one write at a time, and the last choice wins", async () => {
    const { waiting, shown, set } = writer();
    set(null, { helpful: true });
    set({ helpful: true }, { helpful: false });
    set({ helpful: false }, { helpful: false, reason: "other" });
    expect(waiting.map((w) => w.sent)).toEqual(["up"]);
    waiting[0]?.end(true);
    await settle();
    expect(waiting.map((w) => w.sent)).toEqual(["up", "down:other"]);
    waiting[1]?.end(true);
    await settle();
    expect(shown.at(-1)).toEqual([{ helpful: false, reason: "other" }, false]);
  });

  test("a failed save goes back to the last saved score and says so", async () => {
    const { waiting, shown, set } = writer();
    set(null, { helpful: true });
    waiting[0]?.end(true);
    await settle();
    set({ helpful: true }, null);
    expect(waiting[1]?.sent).toBe("none");
    waiting[1]?.end(false);
    await settle();
    expect(shown.at(-1)).toEqual([{ helpful: true }, true]);
  });

  test("a choice made while a save fails is still saved, even the one it began with", async () => {
    const { waiting, shown, set } = writer();
    set(null, { helpful: true });
    set({ helpful: true }, { helpful: false });
    waiting[0]?.end(false);
    await settle();
    // The failed write may have arrived, so going back to no score has to be sent as well.
    set({ helpful: false }, null);
    waiting[1]?.end(false);
    await settle();
    expect(waiting.map((w) => w.sent)).toEqual(["up", "down:", "none"]);
    waiting[2]?.end(true);
    await settle();
    expect(shown.at(-1)).toEqual([null, false]);
    expect(shown.some(([, failed]) => failed)).toBe(false);
  });

  test("choosing the same again during a save that fails sends it again", async () => {
    const { waiting, shown, set } = writer();
    set(null, { helpful: true });
    set({ helpful: true }, { helpful: false });
    set({ helpful: false }, { helpful: true });
    waiting[0]?.end(false);
    await settle();
    expect(waiting.map((w) => w.sent)).toEqual(["up", "up"]);
    waiting[1]?.end(true);
    await settle();
    expect(shown.at(-1)).toEqual([{ helpful: true }, false]);
  });

  test("a chat asked for before a save ended keeps the new score", async () => {
    const { waiting, set, scores, clock } = writer();
    const stale: ChatThread = {
      ...emptyThread(),
      askedAt: 0,
      messages: [{ id: "m1", role: "assistant", content: "x", status: "done", scoreId: "m1" }],
    };
    const reopened = (askedAt = 0) => withScores({ ...stale, askedAt }, scores).messages[0]?.score;
    expect(reopened()).toBeUndefined();
    set(null, { helpful: true });
    expect(reopened()).toEqual({ helpful: true });
    clock.now = 60_000;
    waiting[0]?.end(true);
    await settle();
    expect(reopened()).toEqual({ helpful: true });
    // A later read knows better: the score may have been changed in another window.
    expect(reopened(60_001)).toBeUndefined();

    // The change after it fails; what was saved before it still stands.
    set({ helpful: true }, { helpful: false });
    waiting[1]?.end(false);
    await settle();
    expect(reopened()).toEqual({ helpful: true });
    expect(reopened(60_001)).toBeUndefined();
  });

  test("the calls name the chat and the answer", async () => {
    const { api, seen } = mockApi(() => new Response(null, { status: 204 }));
    await api.scoreAnswer("c1", "m1", { helpful: false, reason: "inaccurate" });
    await api.removeAnswerScore("c1", "m1");
    expect(seen.map((r) => [r.method, r.path, r.body])).toEqual([
      ["PUT", "/v1/chats/c1/messages/m1/score", { helpful: false, reason: "inaccurate" }],
      ["DELETE", "/v1/chats/c1/messages/m1/score", null],
    ]);
  });
});

describe("what it looks like", () => {
  test("the chosen side is pressed, and only Not helpful asks why", () => {
    const pressed = (score: Score) =>
      renderToStaticMarkup(<ScoreButtons score={score} onScore={noop} />)
        .match(/aria-pressed="(true|false)"/g)
        ?.map((m) => m.includes("true"));
    expect(pressed(null)).toEqual([false, false]);
    expect(pressed({ helpful: false })).toEqual([false, true]);
    const why = (score: Score) =>
      renderToStaticMarkup(<ScoreReasons score={score} onScore={noop} />);
    expect(why({ helpful: true })).toBe("");
    expect(why({ helpful: false, reason: "too_long" })).toMatch(
      /aria-pressed="true"[^>]*>Too long</,
    );
  });

  test("an agent's feedback counts ratings, reasons and versions", () => {
    const html = renderToStaticMarkup(
      <FeedbackSummary
        data={{
          days: 30,
          helpful: 18,
          notHelpful: 6,
          reasons: [
            { reason: "wrong_language", count: 4 },
            { reason: null, count: 2 },
          ],
          byVersion: [
            { version: 6, isLive: true, helpful: 14, notHelpful: 3 },
            { version: 5, isLive: false, helpful: 4, notHelpful: 3 },
          ],
        }}
      />,
    );
    expect(html).toContain("18 of 24 rated answers were helpful");
    expect(html).toContain("75% helpful. 6 not helpful.");
    expect(html).toContain("No reason given");
    expect(html).toContain("v6, live");
    expect(html).toContain("14 of 17 helpful");
  });

  test("without ratings it says where they come from", () => {
    const html = renderToStaticMarkup(
      <FeedbackSummary data={{ days: 7, helpful: 0, notHelpful: 0, reasons: [], byVersion: [] }} />,
    );
    expect(html).toContain("No ratings in the last 7 days.");
  });
});
