import { afterEach, describe, expect, test } from "bun:test";
import type { ChatAttachmentDto, MotionStoryboardDto } from "@rantai/api-client";
import { renderToStaticMarkup } from "react-dom/server";
import { type SeenRequest, errorEnvelope, json, mockApi } from "../../../../lib/testing";
import { IDLE_CARD } from "../../../workspace/ArtifactCard";
import { ChatThreadView } from "../../../workspace/ChatThreadView";
import type { ChatThread, ThreadMessage } from "../../../workspace/chatThread";
import { ALL_ON, resetMotionSwitches } from "../switches";
import { StoryboardCardView } from "./MotionStoryboardCard";
import { checkEdit, isStoryboardBody, moveShot, replaceAsset } from "./storyboardModel";
import { createStoryboardStore } from "./storyboardStore";

const CHAT = "0190b2c4-0000-7000-8000-000000000001";
const MSG = "0190b2c4-0000-7000-8000-000000000002";
const SB = "0190b2c4-0000-7000-8000-000000000003";
const PRISM = "0190b2c4-0000-7000-8000-000000000004";
const PACK = "0190b2c4-0000-7000-8000-00000000000a";
const LOGO = "0190b2c4-0000-7000-8000-00000000000b";

const file = (id: string, filename: string): ChatAttachmentDto => ({
  id,
  filename,
  mimeType: "image/png",
  kind: "image",
  byteSize: 1,
  pageCount: 0,
  contentUrl: `/v1/files/${id}/content`,
  createdAt: "2026-12-17T08:00:00.000Z",
});
const FILES = [file(PACK, "pack.png"), file(LOGO, "logo.png")];

function board(patch: Partial<MotionStoryboardDto> = {}): MotionStoryboardDto {
  return {
    id: SB,
    chatId: CHAT,
    messageId: MSG,
    ordinal: 0,
    title: "Sola launch",
    revision: 1,
    state: "draft",
    shots: [
      {
        id: "reveal",
        copy: "Bright by nature.",
        durationFrames: 120,
        assetRefs: [PACK],
        notes: "",
      },
      { id: "citrus", copy: "Real citrus.", durationFrames: 120, assetRefs: [], notes: "Fast" },
      { id: "end", copy: "Find it in stores.", durationFrames: 120, assetRefs: [LOGO], notes: "" },
    ],
    audio: { choice: "none", fileId: null, title: null, license: null },
    assumptions: ["The pack shot is approved."],
    designSystemId: null,
    prismId: null,
    version: null,
    errorCode: null,
    diagnostics: [],
    retryAfterMs: null,
    createdAt: "2026-12-17T08:00:00.000Z",
    updatedAt: "2026-12-17T08:00:00.000Z",
    ...patch,
  };
}

interface Script {
  list?: MotionStoryboardDto[];
  put?: (req: SeenRequest) => Response;
  draft?: (req: SeenRequest) => Response;
  polls?: MotionStoryboardDto[];
}

function harness(script: Script = {}) {
  const polls = [...(script.polls ?? [])];
  let current = script.list?.[0] ?? board();
  const { api, seen } = mockApi((req) => {
    if (req.method === "GET" && req.path.startsWith(`/v1/chats/${CHAT}/motion/storyboards?`)) {
      return json({ data: script.list ?? [current], nextCursor: null });
    }
    if (req.method === "GET" && req.path === `/v1/chats/${CHAT}/motion/storyboards/${SB}`) {
      const next = polls.shift();
      if (next) current = next;
      return json(current);
    }
    if (req.method === "PUT") {
      if (script.put) return script.put(req);
      const body = req.body as Record<string, unknown>;
      current = { ...current, ...(body as object), revision: current.revision + 1 } as never;
      return json(current);
    }
    if (req.method === "POST" && req.path.endsWith("/draft")) {
      if (script.draft) return script.draft(req);
      current = { ...current, state: "building", retryAfterMs: 1200 };
      return json(current, 202);
    }
    return errorEnvelope(404, "not_found", "Not found");
  });
  const timers: { run: () => void; ms: number }[] = [];
  const said: string[] = [];
  const opened: [string, number][] = [];
  const store = createStoryboardStore(() => ({
    api,
    chatId: CHAT,
    messageId: MSG,
    ordinal: 0,
    schedule: (run, ms) => {
      const t = { run, ms };
      timers.push(t);
      return () => timers.splice(timers.indexOf(t), 1);
    },
    announce: (m) => said.push(m),
    openPrism: (id, v) => opened.push([id, v]),
  }));
  const tick = async () => {
    const t = timers.shift();
    t?.run();
    await new Promise((r) => setTimeout(r, 0));
  };
  const html = () =>
    renderToStaticMarkup(
      <StoryboardCardView
        view={store.getSnapshot()}
        store={store}
        files={FILES}
        onOpenPrism={() => undefined}
      />,
    );
  return {
    store,
    seen,
    timers,
    said,
    opened,
    tick,
    html,
    setCurrent: (b: MotionStoryboardDto) => {
      current = b;
    },
  };
}

describe("the storyboard model", () => {
  test("only a motion body with shots and no scenes is a storyboard", () => {
    expect(isStoryboardBody(JSON.stringify({ title: "a", shots: [] }))).toBe(true);
    expect(isStoryboardBody(JSON.stringify({ shots: [], scenes: [] }))).toBe(false);
    expect(isStoryboardBody("{ not json")).toBe(false);
    expect(isStoryboardBody("[]")).toBe(false);
  });

  test("the server's limits are checked before anything is sent", () => {
    const edit = { ...board(), shots: [{ ...board().shots[0], copy: " ", durationFrames: 30 }] };
    const problems = checkEdit(edit as never);
    expect(problems["/shots/0/copy"]).toBe("Add the copy for this shot.");
    expect(problems["/shots"]).toBe("The film must run 3.0 s to 60.0 s.");
    const licensed = checkEdit({
      ...board(),
      audio: { choice: "licensed", fileId: null, title: "", license: null },
    });
    expect(Object.keys(licensed)).toEqual(["/audio/fileId", "/audio/title", "/audio/license"]);
  });

  test("reordering keeps every shot and replacing a file keeps its place", () => {
    const b = board();
    const moved = moveShot(b, 2, -1);
    expect(moved.shots.map((s) => s.id)).toEqual(["reveal", "end", "citrus"]);
    expect(moveShot(b, 0, -1)).toBe(b);
    expect(replaceAsset(b, 0, PACK, LOGO).shots[0]?.assetRefs).toEqual([LOGO]);
  });
});

describe("the storyboard card", () => {
  test("shows shots, durations, referenced files, notes, audio and assumptions", async () => {
    const h = harness();
    await h.store.reload();
    const html = h.html();
    expect(html).toContain("Sola launch");
    expect(html).toContain("3 shots · 12.0 s · No audio");
    expect(html).toContain("Bright by nature.");
    expect(html).toContain("pack.png");
    expect(html).toContain("logo.png");
    expect(html).toContain("Fast");
    expect(html).toContain("The pack shot is approved.");
    expect(html).toContain("Create draft");
    expect(h.seen[0]?.path).toBe(`/v1/chats/${CHAT}/motion/storyboards?messageId=${MSG}`);
  });

  test("an unsaved storyboard says so instead of offering a build", async () => {
    const h = harness({ list: [] });
    await h.store.reload();
    expect(h.html()).toContain("wasn&#x27;t saved, so it can&#x27;t be built");
    expect(h.html()).not.toContain("Create draft");
  });

  test("edits copy, reorders, retimes and replaces a file, then saves the whole storyboard once", async () => {
    const h = harness();
    await h.store.reload();
    h.store.startEdit();
    let edit = h.store.getSnapshot().edit;
    if (!edit) throw new Error("not editing");
    edit = moveShot(edit, 2, -1);
    edit = {
      ...edit,
      shots: edit.shots.map((s, i) => (i === 0 ? { ...s, copy: "Bright, naturally." } : s)),
    };
    edit = {
      ...edit,
      shots: edit.shots.map((s, i) => (i === 1 ? { ...s, durationFrames: 150 } : s)),
    };
    edit = replaceAsset(edit, 0, PACK, LOGO);
    h.store.change(edit);
    const html = h.html();
    // Keyboard paths: every reorder control is a named button, every field is labelled.
    expect(html).toContain('aria-label="Move shot 1 up"');
    expect(html).toContain('aria-label="Move shot 3 down"');
    expect(html).toContain('aria-label="Shot 2 length in seconds"');
    expect(html).toContain("Replace logo.png in shot 1");
    expect(html).toContain("Total 13.0 s");
    expect(await h.store.save()).toBe(true);
    const put = h.seen.find((r) => r.method === "PUT");
    expect(put?.body).toMatchObject({
      expectedRevision: 1,
      title: "Sola launch",
      shots: [
        { id: "reveal", copy: "Bright, naturally.", assetRefs: [LOGO] },
        { id: "end", durationFrames: 150 },
        { id: "citrus" },
      ],
      audio: { choice: "none", fileId: null, title: null, license: null },
    });
    expect(h.store.getSnapshot().edit).toBeNull();
    expect(h.store.getSnapshot().board?.revision).toBe(2);
  });

  test("a stale revision keeps my edit, shows the saved one and saves mine only when asked", async () => {
    let first = true;
    const h = harness({
      put: (req) => {
        if (first) {
          first = false;
          return errorEnvelope(409, "prism_conflict", "Conflict", { latestRevision: 2 });
        }
        return json({ ...board(), ...(req.body as object), revision: 3 });
      },
    });
    await h.store.reload();
    h.setCurrent(board({ revision: 2, title: "Sola launch (theirs)" }));
    h.store.startEdit();
    const edit = h.store.getSnapshot().edit;
    if (!edit) throw new Error("not editing");
    h.store.change({ ...edit, title: "Mine" });
    expect(await h.store.save()).toBe(false);
    const snap = h.store.getSnapshot();
    expect(snap.problem).toMatchObject({ kind: "conflict", latest: { revision: 2 } });
    expect(snap.edit?.title).toBe("Mine");
    expect(h.html()).toContain("changed elsewhere. Your edits are still here.");
    expect(h.html()).toContain("Save mine over it");
    await h.store.keepMine();
    const puts = h.seen.filter((r) => r.method === "PUT").map((r) => r.body);
    expect(puts.map((b) => (b as { expectedRevision: number }).expectedRevision)).toEqual([1, 2]);
    expect(h.store.getSnapshot().board?.revision).toBe(3);
  });

  test("an invalid edit is caught locally and nothing is sent", async () => {
    const h = harness();
    await h.store.reload();
    h.store.startEdit();
    const edit = h.store.getSnapshot().edit;
    if (!edit) throw new Error("not editing");
    h.store.change({ ...edit, shots: edit.shots.map((s) => ({ ...s, copy: "" })) });
    expect(await h.store.save()).toBe(false);
    expect(h.seen.some((r) => r.method === "PUT")).toBe(false);
    const html = h.html();
    expect(html).toContain("Fix the marked fields, then save.");
    expect(html).toContain('aria-invalid="true"');
  });

  test("Create draft polls at the server's pace and opens v1 when ready", async () => {
    const h = harness({
      polls: [
        board({ state: "building", revision: 1, retryAfterMs: 2000 }),
        board({ state: "ready", prismId: PRISM, version: 1 }),
      ],
    });
    await h.store.reload();
    const off = h.store.attach();
    await h.store.createDraft();
    const post = h.seen.find((r) => r.method === "POST");
    expect(post?.body).toEqual({ expectedRevision: 1 });
    expect(post?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(h.store.getSnapshot().board?.state).toBe("building");
    expect(h.html()).toContain("Building the draft. It opens here when it&#x27;s ready.");
    expect(h.html()).toContain('aria-busy="true"');
    expect(h.timers.map((t) => t.ms)).toEqual([1200]);
    await h.tick();
    expect(h.timers.map((t) => t.ms)).toEqual([2000]);
    await h.tick();
    off();
    expect(h.store.getSnapshot().board?.state).toBe("ready");
    expect(h.opened).toEqual([[PRISM, 1]]);
    expect(h.html()).toContain("Open v1");
    expect(h.said).toContain("Draft ready: Sola launch, version 1.");
  });

  test("a failed build shows its code and details, and can be edited and retried", async () => {
    const h = harness({
      polls: [
        board({
          state: "failed",
          errorCode: "motion_invalid",
          diagnostics: ["scenes[1].layers[0]: unknown_field"],
        }),
      ],
    });
    await h.store.reload();
    const off = h.store.attach();
    await h.store.createDraft();
    await h.tick();
    off();
    const html = h.html();
    expect(html).toContain("The draft couldn&#x27;t be built.");
    expect(html).toContain("motion_invalid");
    expect(html).toContain("scenes[1].layers[0]: unknown_field");
    expect(html).toContain("Try again");
    expect(h.opened).toEqual([]);
    h.store.startEdit();
    expect(h.store.getSnapshot().edit).not.toBeNull();
  });

  test("a retried Create draft reuses the same client key", async () => {
    let attempts = 0;
    const h = harness({
      draft: () => {
        attempts += 1;
        if (attempts === 1) return errorEnvelope(500, "internal", "Nope");
        return json(board({ state: "building", retryAfterMs: 1200 }), 202);
      },
    });
    await h.store.reload();
    await h.store.createDraft();
    expect(h.store.getSnapshot().problem).toEqual({ kind: "offline" });
    await h.store.createDraft();
    const posts = h.seen.filter((r) => r.method === "POST" && r.path.endsWith("/draft"));
    expect(posts).toHaveLength(2);
    expect(posts[0]?.headers.get("Idempotency-Key")).toBeTruthy();
    expect(posts[1]?.headers.get("Idempotency-Key")).toBe(
      posts[0]?.headers.get("Idempotency-Key") ?? "",
    );
  });

  test("a build already started elsewhere is shown, not fought over", async () => {
    const h = harness({
      draft: () => errorEnvelope(409, "conflict", "Conflict"),
    });
    await h.store.reload();
    h.setCurrent(board({ state: "building" }));
    await h.store.createDraft();
    expect(h.store.getSnapshot().board?.state).toBe("building");
  });
});

describe("drafting paused by the server", () => {
  afterEach(() => resetMotionSwitches());
  const draftButton = /<button(?=[^>]*disabled="")(?=[^>]*aria-describedby=")[^>]*>Create draft</;

  test("Create draft is off with the reason shown; the storyboard stays readable", async () => {
    const h = harness();
    await h.store.reload();
    expect(h.html()).not.toMatch(draftButton);
    expect(h.html()).not.toContain("Drafting films is paused.");
    resetMotionSwitches({ ...ALL_ON, authoring: false });
    const html = h.html();
    expect(html).toMatch(draftButton);
    expect(html).toContain("Drafting films is paused.");
    expect(html).toContain("Sola launch");
  });

  test("a refusal mid-session shows the same line and keeps the storyboard", async () => {
    const h = harness({ draft: () => errorEnvelope(409, "motion_authoring_paused", "Off.") });
    await h.store.reload();
    await h.store.createDraft();
    expect(h.store.getSnapshot().problem).toEqual({ kind: "paused" });
    expect(h.store.getSnapshot().board?.state).toBe("draft");
    const html = h.html();
    expect(html).toContain("Drafting films is paused.");
    expect(html).not.toContain("Couldn&#x27;t reach the server");
    expect(html).toMatch(draftButton);
  });
});

describe("in the chat", () => {
  const answer = (body: string) =>
    `Here is the plan.\n\n<rantai-artifact id="sola" kind="motion" title="Sola">\n${body}\n</rantai-artifact>`;
  const thread = (content: string): ChatThread => ({
    chatId: CHAT,
    incognito: false,
    streaming: false,
    error: null,
    reconnecting: false,
    stopping: false,
    messages: [{ id: MSG, role: "assistant", content, status: "done" } as ThreadMessage],
  });
  const handlers = {
    stateFor: () => IDLE_CARD,
    storyboard: (m: ThreadMessage, ordinal: number) => <i data-storyboard={`${m.id}:${ordinal}`} />,
  };

  test("a finished storyboard renders as its card; a scene stays an artifact card", () => {
    const sb = renderToStaticMarkup(
      <ChatThreadView
        thread={thread(answer(JSON.stringify({ title: "Sola", shots: [] })))}
        artifacts={handlers}
      />,
    );
    expect(sb).toContain(`data-storyboard="${MSG}:0"`);
    expect(sb).not.toContain("art-card");
    const scene = renderToStaticMarkup(
      <ChatThreadView
        thread={thread(answer(JSON.stringify({ schema: 1, scenes: [] })))}
        artifacts={handlers}
      />,
    );
    expect(scene).not.toContain("data-storyboard");
    expect(scene).toContain("art-card");
  });
});
