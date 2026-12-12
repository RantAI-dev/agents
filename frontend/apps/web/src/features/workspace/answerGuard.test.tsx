import { describe, expect, test } from "bun:test";
import { decodeChatFrame } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { ChatThreadView } from "./ChatThreadView";
import { applyRedaction, retractionNotice } from "./answerGuard";
import {
  type ChatThread,
  type ThreadAction,
  emptyThread,
  threadFromDetail,
  threadReducer,
} from "./chatThread";

const TURN = { userId: "u1", assistantId: "a1" };

function frame(event: string, data: unknown) {
  return { id: "run:7", event, data: JSON.stringify(data) };
}

function streamed(answer: string): ChatThread {
  const actions: ThreadAction[] = [
    { type: "user-sent", turn: TURN, text: "Who is on the team?" },
    {
      type: "stream-event",
      turn: TURN,
      event: { type: "delta", id: "r:1", text: "Who is on the team?" },
    },
    { type: "stream-event", turn: TURN, event: { type: "delta", id: "r:2", text: answer } },
    {
      type: "stream-event",
      turn: TURN,
      event: {
        type: "citations",
        id: "r:3",
        citations: [
          {
            index: 1,
            docId: "d",
            kbId: "k",
            title: "HR",
            filename: "hr.pdf",
            snippet: "s",
            page: 1,
            score: 1,
          },
        ],
      },
    },
  ];
  return actions.reduce(threadReducer, emptyThread());
}

const answer = (t: ChatThread) => t.messages.find((m) => m.id === TURN.assistantId);

describe("guardrail frames", () => {
  test("decode the server's snake_case retract and redact frames", () => {
    expect(
      decodeChatFrame(frame("retract", { kind: "retract", reason_code: "pii", slot: 0 })),
    ).toEqual({
      type: "retract",
      id: "run:7",
      reasonCode: "pii",
      slot: 0,
    });
    expect(
      decodeChatFrame(
        frame("redact", { kind: "redact", start: 4, end: 20, label: "NIK", slot: 0 }),
      ),
    ).toEqual({ type: "redact", id: "run:7", start: 4, end: 20, label: "NIK", slot: 0 });
  });

  test("drop a redact frame whose span is malformed instead of guessing", () => {
    expect(decodeChatFrame(frame("redact", { start: 9, end: 3, label: "NIK" }))).toBeNull();
    expect(decodeChatFrame(frame("redact", { start: "4", end: 9, label: "NIK" }))).toBeNull();
  });

  test("a retract withdraws the answer's text, sources and steps", () => {
    const t = threadReducer(streamed("Budi, NIK 3171234567890001."), {
      type: "stream-event",
      turn: TURN,
      event: { type: "retract", id: "r:4", reasonCode: "policy", slot: 0 },
    });
    const a = answer(t);
    expect(a?.content).toBe("");
    expect(a?.citations).toBeUndefined();
    expect(a?.retracted).toEqual({ reasonCode: "policy" });
    expect(t.lastEventId).toBe("r:4");
  });

  test("a redact masks the span using UTF-16 offsets, even after an emoji", () => {
    const text = "👋 NIK 3171234567890001 ok";
    const start = text.indexOf("3171");
    const t = threadReducer(streamed(text), {
      type: "stream-event",
      turn: TURN,
      event: { type: "redact", id: "r:4", start, end: start + 16, label: "NIK", slot: 0 },
    });
    expect(answer(t)?.content).toBe("👋 NIK [NIK] ok");
  });

  test("two redacts, sent last span first, both land on the right text", () => {
    const text = "mail bob@example.test or amy@example.test now";
    const masked = [text.indexOf("amy"), text.indexOf("bob")].reduce(
      (t, start, i) =>
        threadReducer(t, {
          type: "stream-event",
          turn: TURN,
          event: {
            type: "redact",
            id: `r:${4 + i}`,
            start,
            end: start + 16,
            label: "EMAIL",
            slot: 0,
          },
        }),
      streamed(text),
    );
    expect(answer(masked)?.content).toBe("mail [EMAIL] or [EMAIL] now");
  });

  test("tie answers (slot 1) don't touch the main answer yet", () => {
    const t = threadReducer(streamed("kept"), {
      type: "stream-event",
      turn: TURN,
      event: { type: "retract", id: "r:4", reasonCode: "policy", slot: 1 },
    });
    expect(answer(t)?.content).toBe("kept");
    expect(answer(t)?.retracted).toBeUndefined();
  });

  test("applyRedaction ignores a span outside the text", () => {
    expect(applyRedaction("short", 2, 99, "NIK")).toBe("short");
    expect(applyRedaction("abc", 0, 1, " ")).toBe("[REDACTED]bc");
  });

  test("the thread shows the notice, never the withdrawn text, and offers Try again", () => {
    let t = threadReducer(streamed("Budi, NIK 3171234567890001."), {
      type: "stream-event",
      turn: TURN,
      event: { type: "retract", id: "r:4", reasonCode: "pii", slot: 0 },
    });
    t = threadReducer(t, {
      type: "stream-ended",
      turn: TURN,
      result: { runId: "r", lastEventId: "r:4", outcome: "done" },
    });
    const html = renderToStaticMarkup(<ChatThreadView thread={t} onRetry={() => undefined} />);
    expect(html).toContain(retractionNotice("pii"));
    expect(html).not.toContain("3171234567890001");
    expect(html).toContain("Try again");
    // The user's prompt keeps its Copy; the withdrawn answer offers nothing to copy.
    expect(html.slice(html.indexOf("msg--assistant"))).not.toContain("Copy");
  });

  test("a withdrawn answer reloaded from history is still shown as withdrawn", () => {
    const at = "2026-12-09T10:00:00.000Z";
    const t = threadFromDetail({
      session: {
        id: "c1",
        title: "t",
        isIncognito: false,
        createdAt: at,
        updatedAt: at,
        projectId: null,
      },
      messages: [
        { id: "m1", role: "user", content: "q", seq: 1, createdAt: at, status: "active" },
        { id: "m2", role: "assistant", content: "", seq: 2, createdAt: at, status: "retracted" },
      ],
    } as unknown as Parameters<typeof threadFromDetail>[0]);
    expect(t.messages.find((m) => m.id === "m2")?.retracted).toEqual({ reasonCode: "policy" });
    expect(t.messages.find((m) => m.id === "m1")?.retracted).toBeUndefined();
  });

  test("a blocked prompt explains what to change; withdrawn answers say why", () => {
    expect(retractionNotice("pii_input")).toContain("Remove it and try again");
    expect(retractionNotice("pii_output")).toBe(retractionNotice("pii"));
    expect(retractionNotice("something_new")).toContain("AI policy");
    expect(retractionNotice("safety_input")).toContain("wasn't sent");
    expect(retractionNotice("safety_unavailable")).toContain("Try again in a moment");
    expect(retractionNotice("model_refusal")).toContain("The model declined");
    expect(retractionNotice("safety_output")).toBe(retractionNotice("something_new"));
  });
});
